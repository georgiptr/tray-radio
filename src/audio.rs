use std::ffi::c_void;
use std::mem::{ManuallyDrop, size_of};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::{
    CALLBACK_EVENT, HWAVEOUT, WAVE_FORMAT_PCM, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR, WHDR_DONE,
    WHDR_PREPARED, waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutReset,
    waveOutUnprepareHeader, waveOutWrite,
};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFMediaBuffer, IMFSample, IMFTransform, MF_API_VERSION,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_AAC_PAYLOAD_TYPE,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_MT_USER_DATA, MFAudioFormat_AAC, MFAudioFormat_MP3, MFAudioFormat_PCM, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Audio, MFSTARTUP_NOSOCKET, MFShutdown,
    MFStartup, MFT_CATEGORY_AUDIO_DECODER, MFT_ENUM_FLAG_LOCALMFT, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_OUTPUT_DATA_BUFFER, MFT_REGISTER_TYPE_INFO, MFTEnumEx,
};
use windows::Win32::Networking::WinHttp::{
    ICU_DECODE, URL_COMPONENTS, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_FLAG_SECURE, WINHTTP_QUERY_CONTENT_TYPE, WINHTTP_QUERY_CUSTOM,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders,
    WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{PCWSTR, PWSTR};

use crate::framing::{AudioFrame, FrameExtractor, FrameRing, StreamCodec};
use crate::icy::IcyDemuxer;
use crate::prefetch;

const WAVE_SLOTS: usize = 50; // 50 x 100ms = 5.0s jitter buffer
const PREBUFFER_CHUNKS: usize = 4; // 400ms initial cushion before waveOut starts

#[derive(Debug, Clone)]
pub enum AudioEvent {
    Playing {
        generation: u64,
    },
    IcyTitle {
        generation: u64,
        title: Option<String>,
    },
    Error {
        generation: u64,
        reason: String,
    },
    /// A background (prefetched) stream failed; it is retried once while still wanted.
    PrefetchFailed {
        url: String,
        reason: String,
        retrying: bool,
    },
}

enum AudioCommand {
    /// Play `url`, taking over its prefetched stream when there is one, and keep
    /// exactly `prefetch` streaming in the background (the station left included).
    Play {
        url: String,
        generation: u64,
        prefetch: Vec<String>,
    },
    /// Keep exactly these stations streaming in the background.
    Prefetch(Vec<String>),
    Stop,
    Shutdown,
}

/// Single-owner audio worker (`SINGLE_OWNER`, `BOUNDED_BACKGROUND_WORK`).
/// Streams over WinHTTP with inline ICY metadata, decodes MP3/AAC/AAC+ via
/// Media Foundation MFTs, and plays PCM via Win32 `waveOut`. For fast station
/// switching it also keeps a bounded set of stations streaming into short buffers
/// without decoding them, and promotes one to playback on Play.
pub struct AudioWorker {
    tx: Sender<AudioCommand>,
    thread: Option<JoinHandle<()>>,
}

impl AudioWorker {
    pub fn spawn<F>(fake_mode: bool, on_event: F) -> Self
    where
        F: Fn(AudioEvent) + Send + Sync + 'static,
    {
        let (tx, rx) = mpsc::channel::<AudioCommand>();
        let on_event = Arc::new(on_event);
        let handle = thread::Builder::new()
            .name("tray-radio-audio".to_string())
            .spawn(move || {
                if fake_mode {
                    run_fake_loop(rx, &*on_event);
                } else {
                    run_controller_loop(rx, on_event);
                }
            })
            .expect("failed to spawn audio worker thread");

        Self {
            tx,
            thread: Some(handle),
        }
    }

    pub fn play(&self, generation: u64, url: String, prefetch: Vec<String>) {
        let _ = self.tx.send(AudioCommand::Play {
            url,
            generation,
            prefetch,
        });
    }

    pub fn prefetch(&self, urls: Vec<String>) {
        let _ = self.tx.send(AudioCommand::Prefetch(urls));
    }

    pub fn stop(&self) {
        let _ = self.tx.send(AudioCommand::Stop);
    }
}

impl Drop for AudioWorker {
    fn drop(&mut self) {
        let _ = self.tx.send(AudioCommand::Shutdown);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

const FAKE_CONNECT: Duration = Duration::from_millis(120);
const FAKE_TITLE: &str = "Dev Synth - Simulated Stream";

/// Dry-run audio for development and tests: no network or sound. A station connects
/// after a short delay, or at once when it was prefetched.
fn run_fake_loop<F: Fn(AudioEvent)>(rx: Receiver<AudioCommand>, on_event: &F) {
    let started = |generation: u64| {
        on_event(AudioEvent::Playing { generation });
        on_event(AudioEvent::IcyTitle {
            generation,
            title: Some(FAKE_TITLE.to_string()),
        });
    };
    let mut connecting: Option<u64> = None;
    let mut prefetched: Vec<String> = Vec::new();
    loop {
        let cmd = if connecting.is_some() {
            rx.recv_timeout(FAKE_CONNECT)
        } else {
            rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        };
        match cmd {
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(generation) = connecting.take() {
                    started(generation);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) | Ok(AudioCommand::Shutdown) => break,
            Ok(AudioCommand::Play {
                url,
                generation,
                prefetch,
            }) => {
                if prefetched.contains(&url) {
                    connecting = None;
                    started(generation);
                } else {
                    connecting = Some(generation);
                }
                prefetched = prefetch;
            }
            Ok(AudioCommand::Prefetch(urls)) => prefetched = urls,
            Ok(AudioCommand::Stop) => connecting = None,
        }
    }
}

struct CancelToken {
    cancelled: AtomicBool,
    req_handle: Mutex<Option<isize>>,
}

impl CancelToken {
    fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            req_handle: Mutex::new(None),
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn set_request(&self, handle: *mut c_void) {
        if let Ok(mut g) = self.req_handle.lock() {
            if self.is_cancelled() {
                unsafe {
                    let _ = WinHttpCloseHandle(handle);
                }
            } else {
                *g = Some(handle as isize);
            }
        }
    }

    fn clear_request(&self) -> Option<*mut c_void> {
        self.req_handle
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .map(|h| h as *mut c_void)
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(h) = self.clear_request() {
            unsafe {
                let _ = WinHttpCloseHandle(h);
            }
        }
    }
}

/// `StreamControl::mode` while the stream only buffers (generations start at 1).
const MODE_PREFETCH: u64 = 0;
/// `StreamControl::mode` once the stream thread has given up; it cannot be promoted.
const MODE_DEAD: u64 = u64::MAX;

/// Shared between the audio worker and one stream thread. `mode` is the playback
/// generation while playing, or `MODE_PREFETCH` / `MODE_DEAD`. Promotion, demotion
/// and the thread's exit all use compare-and-swap, so the worker never promotes a
/// stream that is quietly exiting.
struct StreamControl {
    cancel: CancelToken,
    mode: AtomicU64,
}

impl StreamControl {
    fn new(mode: u64) -> Self {
        Self {
            cancel: CancelToken::new(),
            mode: AtomicU64::new(mode),
        }
    }

    /// The generation to play for, or `None` while buffering (or dead).
    fn generation(&self) -> Option<u64> {
        match self.mode.load(Ordering::Acquire) {
            MODE_PREFETCH | MODE_DEAD => None,
            generation => Some(generation),
        }
    }

    fn swap_mode(&self, from: u64, to: u64) -> bool {
        self.mode
            .compare_exchange(from, to, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Waits up to `delay`; returns early when promoted. False when cancelled.
    fn wait_unless_promoted(&self, delay: Duration) -> bool {
        let until = Instant::now() + delay;
        while Instant::now() < until && !self.cancel.is_cancelled() && self.generation().is_none() {
            thread::sleep(Duration::from_millis(50));
        }
        !self.cancel.is_cancelled()
    }
}

struct StreamHandle {
    url: String,
    control: Arc<StreamControl>,
    join: Option<JoinHandle<()>>,
}

impl StreamHandle {
    fn spawn<F>(url: String, mode: u64, on_event: &Arc<F>) -> Result<Self, String>
    where
        F: Fn(AudioEvent) + Send + Sync + 'static,
    {
        let control = Arc::new(StreamControl::new(mode));
        let worker_control = Arc::clone(&control);
        let cb = Arc::clone(on_event);
        let worker_url = url.clone();
        let join = thread::Builder::new()
            .name("tray-radio-stream".to_string())
            .spawn(move || run_stream(&worker_url, &worker_control, &*cb))
            .map_err(|e| format!("failed to spawn stream thread: {e}"))?;
        Ok(Self {
            url,
            control,
            join: Some(join),
        })
    }

    fn is_finished(&self) -> bool {
        self.join.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Takes a buffering stream over for playback; false if it already gave up.
    fn promote(&self, generation: u64) -> bool {
        self.control.swap_mode(MODE_PREFETCH, generation)
    }

    /// Stops playback but keeps the stream buffering in the background.
    fn demote(&self) {
        if let Some(generation) = self.control.generation() {
            self.control.swap_mode(generation, MODE_PREFETCH);
        }
    }

    fn cancel(&self) {
        self.control.cancel.cancel();
    }
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        self.cancel();
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

/// Stops streams: cancels all first so their threads wind down together, then joins.
fn stop_all(streams: Vec<StreamHandle>) {
    for stream in &streams {
        stream.cancel();
    }
    drop(streams);
}

/// Owns the playing stream and the prefetched ones (`SINGLE_OWNER`).
struct StreamPool<F> {
    on_event: Arc<F>,
    active: Option<StreamHandle>,
    prefetched: Vec<StreamHandle>,
}

impl<F> StreamPool<F>
where
    F: Fn(AudioEvent) + Send + Sync + 'static,
{
    fn play(&mut self, url: String, generation: u64, prefetch: &[String]) {
        if let Some(old) = self.active.take() {
            if old.url == url {
                stop_all(vec![old]);
            } else {
                old.demote();
                self.prefetched.push(old);
            }
        }
        let (finished, live): (Vec<_>, Vec<_>) = self
            .prefetched
            .drain(..)
            .partition(StreamHandle::is_finished);
        self.prefetched = live;
        stop_all(finished);

        let promoted = self
            .prefetched
            .iter()
            .position(|s| s.url == url)
            .map(|i| self.prefetched.remove(i))
            .filter(|s| s.promote(generation));
        self.active = match promoted {
            Some(stream) => Some(stream),
            None => match StreamHandle::spawn(url, generation, &self.on_event) {
                Ok(stream) => Some(stream),
                Err(reason) => {
                    (self.on_event)(AudioEvent::Error { generation, reason });
                    None
                }
            },
        };
        self.set_prefetch(prefetch);
    }

    /// Keeps exactly `urls` buffering in the background (never the playing station).
    fn set_prefetch(&mut self, urls: &[String]) {
        let active_url = self.active.as_ref().map(|s| s.url.as_str());
        let (keep, unwanted): (Vec<_>, Vec<_>) = self
            .prefetched
            .drain(..)
            .partition(|s| urls.contains(&s.url) && Some(s.url.as_str()) != active_url);
        self.prefetched = keep;
        stop_all(unwanted);
        for url in urls {
            if Some(url.as_str()) == active_url || self.prefetched.iter().any(|s| s.url == *url) {
                continue;
            }
            match StreamHandle::spawn(url.clone(), MODE_PREFETCH, &self.on_event) {
                Ok(stream) => self.prefetched.push(stream),
                Err(reason) => (self.on_event)(AudioEvent::PrefetchFailed {
                    url: url.clone(),
                    reason,
                    retrying: false,
                }),
            }
        }
    }

    fn stop(&mut self) {
        if let Some(active) = self.active.take() {
            stop_all(vec![active]);
        }
    }

    fn shutdown(&mut self) {
        let mut all = std::mem::take(&mut self.prefetched);
        all.extend(self.active.take());
        stop_all(all);
    }
}

fn run_controller_loop<F>(rx: Receiver<AudioCommand>, on_event: Arc<F>)
where
    F: Fn(AudioEvent) + Send + Sync + 'static,
{
    let mut pool = StreamPool {
        on_event,
        active: None,
        prefetched: Vec::new(),
    };
    while let Ok(cmd) = rx.recv() {
        match cmd {
            AudioCommand::Play {
                url,
                generation,
                prefetch,
            } => pool.play(url, generation, &prefetch),
            AudioCommand::Prefetch(urls) => pool.set_prefetch(&urls),
            AudioCommand::Stop => pool.stop(),
            AudioCommand::Shutdown => break,
        }
    }
    pool.shutdown();
}

/// One stream thread: connects, buffers or plays as `control` says, and reports how
/// it ended. A playing stream reports its failure (the controller reconnects); a
/// buffering one is retried once after `RETRY_DELAY_MS`, then gives up quietly.
fn run_stream<F: Fn(AudioEvent)>(url: &str, control: &StreamControl, on_event: &F) {
    let mut retried = false;
    loop {
        let result = stream_session(url, control, on_event);
        if control.cancel.is_cancelled() {
            break;
        }
        let reason = match result {
            Ok(()) => break,
            Err(reason) => reason,
        };
        if let Some(generation) = control.generation() {
            on_event(AudioEvent::Error { generation, reason });
            break;
        }
        if !retried {
            retried = true;
            on_event(AudioEvent::PrefetchFailed {
                url: url.to_string(),
                reason,
                retrying: true,
            });
            if control.wait_unless_promoted(Duration::from_millis(prefetch::RETRY_DELAY_MS)) {
                continue;
            }
            break;
        }
        if control.swap_mode(MODE_PREFETCH, MODE_DEAD) {
            on_event(AudioEvent::PrefetchFailed {
                url: url.to_string(),
                reason,
                retrying: false,
            });
            return;
        }
        // Promoted just as it failed: report it like any playing stream.
        if let Some(generation) = control.generation() {
            on_event(AudioEvent::Error { generation, reason });
        }
        break;
    }
    control.mode.store(MODE_DEAD, Ordering::Release);
}

struct ComMfGuard {
    com_ok: bool,
    mf_ok: bool,
}

impl ComMfGuard {
    fn init() -> Result<Self, String> {
        // SAFETY: Paired with MFShutdown/CoUninitialize in Drop on the same thread.
        let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        let mf_res = unsafe { MFStartup(MF_API_VERSION, MFSTARTUP_NOSOCKET) };
        if let Err(e) = mf_res {
            if com_ok {
                unsafe { CoUninitialize() };
            }
            return Err(format!("MFStartup failed: {e}"));
        }
        Ok(Self {
            com_ok,
            mf_ok: true,
        })
    }
}

impl Drop for ComMfGuard {
    fn drop(&mut self) {
        if self.mf_ok {
            unsafe {
                let _ = MFShutdown();
            }
        }
        if self.com_ok {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

struct MfAudioDecoder {
    mft: IMFTransform,
    sample_rate: u32,
    channels: u32,
}

impl MfAudioDecoder {
    fn new(codec: StreamCodec, sr: u32, ch: u32) -> Result<Self, String> {
        let subtype = match codec {
            StreamCodec::Aac => MFAudioFormat_AAC,
            StreamCodec::Mp3 => MFAudioFormat_MP3,
        };
        let input_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Audio,
            guidSubtype: subtype,
        };

        unsafe {
            let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            MFTEnumEx(
                MFT_CATEGORY_AUDIO_DECODER,
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&input_info),
                None,
                &mut activates,
                &mut count,
            )
            .map_err(|e| format!("MFTEnumEx failed: {e}"))?;

            if count == 0 || activates.is_null() {
                if !activates.is_null() {
                    CoTaskMemFree(Some(activates.cast::<c_void>()));
                }
                return Err("no Windows audio decoder found for stream codec".to_string());
            }

            let slice = std::slice::from_raw_parts_mut(activates, count as usize);
            let mft_res: Result<IMFTransform, String> = slice[0]
                .as_ref()
                .ok_or_else(|| "empty decoder activate".to_string())
                .and_then(|act| {
                    act.ActivateObject()
                        .map_err(|e| format!("ActivateObject failed: {e}"))
                });
            for slot in slice.iter_mut() {
                drop(slot.take());
            }
            CoTaskMemFree(Some(activates.cast::<c_void>()));
            let mft = mft_res?;

            let in_type = MFCreateMediaType().map_err(|e| format!("MFCreateMediaType: {e}"))?;
            in_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .map_err(|e| format!("SetGUID major: {e}"))?;
            in_type
                .SetGUID(&MF_MT_SUBTYPE, &subtype)
                .map_err(|e| format!("SetGUID subtype: {e}"))?;
            in_type
                .SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sr)
                .map_err(|e| format!("SetUINT32 sr: {e}"))?;
            in_type
                .SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, ch)
                .map_err(|e| format!("SetUINT32 ch: {e}"))?;

            match codec {
                StreamCodec::Aac => {
                    // ADTS payload type (1) + 12-byte HEAACWAVEINFO header.
                    in_type
                        .SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 1)
                        .map_err(|e| format!("SetUINT32 aac payload: {e}"))?;
                    let user_data: [u8; 12] = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
                    in_type
                        .SetBlob(&MF_MT_USER_DATA, &user_data)
                        .map_err(|e| format!("SetBlob user data: {e}"))?;
                }
                StreamCodec::Mp3 => {
                    in_type
                        .SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 16000)
                        .map_err(|e| format!("SetUINT32 avg bps: {e}"))?;
                    in_type
                        .SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 1)
                        .map_err(|e| format!("SetUINT32 block align: {e}"))?;
                }
            }

            mft.SetInputType(0, &in_type, 0)
                .map_err(|e| format!("SetInputType: {e}"))?;

            let (out_sr, out_ch) = select_pcm16_output(&mft)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(|e| format!("BEGIN_STREAMING: {e}"))?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(|e| format!("START_OF_STREAM: {e}"))?;

            Ok(Self {
                mft,
                sample_rate: out_sr,
                channels: out_ch,
            })
        }
    }

    fn decode_frame(&mut self, frame: &[u8], out_pcm: &mut Vec<u8>) -> Result<(), String> {
        unsafe {
            let in_sample: IMFSample =
                MFCreateSample().map_err(|e| format!("MFCreateSample: {e}"))?;
            let in_buf: IMFMediaBuffer = MFCreateMemoryBuffer(frame.len() as u32)
                .map_err(|e| format!("MFCreateMemoryBuffer: {e}"))?;
            let mut ptr = std::ptr::null_mut();
            in_buf
                .Lock(&mut ptr, None, None)
                .map_err(|e| format!("in_buf.Lock: {e}"))?;
            std::ptr::copy_nonoverlapping(frame.as_ptr(), ptr, frame.len());
            let _ = in_buf.Unlock();
            in_buf
                .SetCurrentLength(frame.len() as u32)
                .map_err(|e| format!("SetCurrentLength: {e}"))?;
            in_sample
                .AddBuffer(&in_buf)
                .map_err(|e| format!("AddBuffer: {e}"))?;

            // Ignore transient MF_E_NOTACCEPTING; we drain output right after.
            let _ = self.mft.ProcessInput(0, &in_sample, 0);

            loop {
                let info = self
                    .mft
                    .GetOutputStreamInfo(0)
                    .map_err(|e| format!("GetOutputStreamInfo: {e}"))?;
                let out_sample: IMFSample =
                    MFCreateSample().map_err(|e| format!("MFCreateSample out: {e}"))?;
                let out_buf: IMFMediaBuffer = MFCreateMemoryBuffer(info.cbSize.max(16384))
                    .map_err(|e| format!("MFCreateMemoryBuffer out: {e}"))?;
                out_sample
                    .AddBuffer(&out_buf)
                    .map_err(|e| format!("AddBuffer out: {e}"))?;

                let mut out_data = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(Some(out_sample)),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let res = self.mft.ProcessOutput(0, &mut out_data, &mut status);
                let produced_sample = ManuallyDrop::take(&mut out_data[0].pSample);
                let _events = ManuallyDrop::take(&mut out_data[0].pEvents);

                match res {
                    Ok(()) => {
                        if let Some(sample) = produced_sample
                            && let Ok(buf) = sample.ConvertToContiguousBuffer()
                        {
                            let mut p = std::ptr::null_mut();
                            let mut cur_len = 0u32;
                            if buf.Lock(&mut p, None, Some(&mut cur_len)).is_ok() {
                                if cur_len > 0 && !p.is_null() {
                                    let slice = std::slice::from_raw_parts(p, cur_len as usize);
                                    out_pcm.extend_from_slice(slice);
                                }
                                let _ = buf.Unlock();
                            }
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        let (nsr, nch) = select_pcm16_output(&self.mft)?;
                        self.sample_rate = nsr;
                        self.channels = nch;
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                    Err(e) => return Err(format!("ProcessOutput failed: {e}")),
                }
            }
            Ok(())
        }
    }
}

unsafe fn select_pcm16_output(mft: &IMFTransform) -> Result<(u32, u32), String> {
    let mut idx = 0u32;
    while let Ok(out_type) = unsafe { mft.GetOutputAvailableType(0, idx) } {
        let is_pcm16 = unsafe {
            out_type.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFAudioFormat_PCM)
                && out_type.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE).ok() == Some(16)
        };
        if is_pcm16 {
            let sr = unsafe { out_type.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND) }
                .map_err(|e| format!("output sr: {e}"))?;
            let ch = unsafe { out_type.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) }
                .map_err(|e| format!("output ch: {e}"))?;
            unsafe { mft.SetOutputType(0, &out_type, 0) }
                .map_err(|e| format!("SetOutputType: {e}"))?;
            return Ok((sr, ch));
        }
        idx += 1;
    }
    Err("decoder did not offer 16-bit PCM output".to_string())
}

struct WaveSlot {
    hdr: WAVEHDR,
    buf: Vec<u8>,
    submitted: bool,
}

struct WaveOutPlayer {
    hwo: HWAVEOUT,
    done_event: HANDLE,
    slots: Box<[WaveSlot]>,
    sample_rate: u32,
    channels: u32,
}

impl WaveOutPlayer {
    fn open(sample_rate: u32, channels: u32) -> Result<Self, String> {
        let block_align = (channels * 2) as u16;
        let avg_bps = sample_rate * u32::from(block_align);
        let fmt = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: channels as u16,
            nSamplesPerSec: sample_rate,
            nAvgBytesPerSec: avg_bps,
            nBlockAlign: block_align,
            wBitsPerSample: 16,
            cbSize: 0,
        };

        let done_event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|e| format!("CreateEventW: {e}"))?;

        let mut hwo = HWAVEOUT::default();
        let mmr = unsafe {
            waveOutOpen(
                Some(&mut hwo),
                WAVE_MAPPER,
                &fmt,
                Some(done_event.0 as usize),
                Some(0),
                CALLBACK_EVENT,
            )
        };
        if mmr != 0 {
            unsafe {
                let _ = CloseHandle(done_event);
            }
            return Err(format!("waveOutOpen failed (MMRESULT {mmr})"));
        }

        let slots: Box<[WaveSlot]> = (0..WAVE_SLOTS)
            .map(|_| WaveSlot {
                hdr: WAVEHDR::default(),
                buf: Vec::new(),
                submitted: false,
            })
            .collect();

        Ok(Self {
            hwo,
            done_event,
            slots,
            sample_rate,
            channels,
        })
    }

    fn write_chunk(&mut self, pcm: &[u8], cancel: &CancelToken) -> Result<(), String> {
        loop {
            if cancel.is_cancelled() {
                return Ok(());
            }
            if let Some(slot) = self
                .slots
                .iter_mut()
                .find(|s| !s.submitted || (s.hdr.dwFlags & WHDR_DONE) != 0)
            {
                unsafe {
                    if (slot.hdr.dwFlags & WHDR_PREPARED) != 0 {
                        let _ = waveOutUnprepareHeader(
                            self.hwo,
                            &mut slot.hdr,
                            size_of::<WAVEHDR>() as u32,
                        );
                    }
                    slot.buf.clear();
                    slot.buf.extend_from_slice(pcm);
                    slot.hdr = WAVEHDR {
                        lpData: windows::core::PSTR(slot.buf.as_mut_ptr()),
                        dwBufferLength: slot.buf.len() as u32,
                        ..Default::default()
                    };
                    let prep =
                        waveOutPrepareHeader(self.hwo, &mut slot.hdr, size_of::<WAVEHDR>() as u32);
                    if prep != 0 {
                        return Err(format!("waveOutPrepareHeader failed ({prep})"));
                    }
                    let wr = waveOutWrite(self.hwo, &mut slot.hdr, size_of::<WAVEHDR>() as u32);
                    if wr != 0 {
                        let _ = waveOutUnprepareHeader(
                            self.hwo,
                            &mut slot.hdr,
                            size_of::<WAVEHDR>() as u32,
                        );
                        return Err(format!("waveOutWrite failed ({wr})"));
                    }
                    slot.submitted = true;
                }
                return Ok(());
            }
            unsafe {
                let _ = WaitForSingleObject(self.done_event, 50);
            }
        }
    }
}

impl Drop for WaveOutPlayer {
    fn drop(&mut self) {
        unsafe {
            let _ = waveOutReset(self.hwo);
            for slot in &mut self.slots {
                if (slot.hdr.dwFlags & WHDR_PREPARED) != 0 {
                    let _ = waveOutUnprepareHeader(
                        self.hwo,
                        &mut slot.hdr,
                        size_of::<WAVEHDR>() as u32,
                    );
                }
            }
            let _ = waveOutClose(self.hwo);
            let _ = CloseHandle(self.done_event);
        }
    }
}

fn stream_session<F: Fn(AudioEvent)>(
    url: &str,
    control: &StreamControl,
    on_event: &F,
) -> Result<(), String> {
    let cancel = &control.cancel;
    let mut host_buf = vec![0u16; 256];
    let mut path_buf = vec![0u16; 2048];
    let mut comps = URL_COMPONENTS {
        dwStructSize: size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: PWSTR(host_buf.as_mut_ptr()),
        dwHostNameLength: host_buf.len() as u32,
        lpszUrlPath: PWSTR(path_buf.as_mut_ptr()),
        dwUrlPathLength: path_buf.len() as u32,
        ..Default::default()
    };
    let url_w = wide_null(url);
    unsafe { WinHttpCrackUrl(&url_w[..url_w.len() - 1], ICU_DECODE.0, &mut comps) }
        .map_err(|e| format!("invalid stream URL: {e}"))?;

    let host = String::from_utf16_lossy(&host_buf[..comps.dwHostNameLength as usize]);
    let path = String::from_utf16_lossy(&path_buf[..comps.dwUrlPathLength as usize]);
    let is_https = comps.nScheme.0 == 2;
    let port = comps.nPort;

    let ua = wide_null("TrayRadio/1.0");
    let sess_raw = unsafe {
        WinHttpOpen(
            PCWSTR(ua.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    if sess_raw.is_null() {
        return Err("WinHttpOpen failed".to_string());
    }
    let _sess = WinHttpHandle(sess_raw);
    unsafe {
        let _ = WinHttpSetTimeouts(sess_raw, 10_000, 10_000, 10_000, 12_000);
    }

    let host_w = wide_null(&host);
    let conn_raw = unsafe { WinHttpConnect(sess_raw, PCWSTR(host_w.as_ptr()), port, 0) };
    if conn_raw.is_null() {
        return Err("WinHttpConnect failed".to_string());
    }
    let _conn = WinHttpHandle(conn_raw);

    let verb = wide_null("GET");
    let path_w = wide_null(if path.is_empty() { "/" } else { &path });
    let flags = if is_https {
        WINHTTP_FLAG_SECURE
    } else {
        Default::default()
    };
    let req_raw = unsafe {
        WinHttpOpenRequest(
            conn_raw,
            PCWSTR(verb.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    };
    if req_raw.is_null() {
        return Err("WinHttpOpenRequest failed".to_string());
    }
    cancel.set_request(req_raw);
    if cancel.is_cancelled() {
        return Ok(());
    }

    let result = run_http_decode_loop(req_raw, url, control, on_event);

    if let Some(h) = cancel.clear_request() {
        unsafe {
            let _ = WinHttpCloseHandle(h);
        }
    }
    result
}

/// Decoding and `waveOut` for a stream while it is the one playing. Dropped when the
/// stream goes back to buffering. Fields drop in order, so the decoder and player are
/// released before Media Foundation and COM shut down on this thread.
struct Playback {
    generation: u64,
    decoder: Option<MfAudioDecoder>,
    wave: Option<WaveOutPlayer>,
    _com: ComMfGuard,
    codec: StreamCodec,
    pcm_pending: Vec<u8>,
    prebuffer: Vec<Vec<u8>>,
    first_pcm_at: Option<Instant>,
    reported_playing: bool,
    /// The song title, sent once playback is confirmed (the controller only takes
    /// titles while playing).
    title: Option<String>,
}

impl Playback {
    fn start(generation: u64, codec: StreamCodec, title: Option<String>) -> Result<Self, String> {
        Ok(Self {
            generation,
            decoder: None,
            wave: None,
            _com: ComMfGuard::init()?,
            codec,
            pcm_pending: Vec::with_capacity(64 * 1024),
            prebuffer: Vec::with_capacity(PREBUFFER_CHUNKS),
            first_pcm_at: None,
            reported_playing: false,
            title,
        })
    }

    fn set_title<F: Fn(AudioEvent)>(&mut self, title: Option<String>, on_event: &F) {
        if self.reported_playing {
            on_event(AudioEvent::IcyTitle {
                generation: self.generation,
                title: title.clone(),
            });
        }
        self.title = title;
    }

    fn feed<F: Fn(AudioEvent)>(
        &mut self,
        frame: &AudioFrame,
        cancel: &CancelToken,
        on_event: &F,
    ) -> Result<(), String> {
        let dec = match self.decoder.as_mut() {
            Some(d) => d,
            None => {
                let d = MfAudioDecoder::new(self.codec, frame.sample_rate, frame.channels)?;
                self.decoder.insert(d)
            }
        };
        dec.decode_frame(&frame.data, &mut self.pcm_pending)?;

        let sr = dec.sample_rate;
        let ch = dec.channels;
        let block_align = (ch * 2) as usize;
        let chunk_size = (((sr * ch * 2) / 10) as usize / block_align).max(1) * block_align;

        while self.pcm_pending.len() >= chunk_size {
            if cancel.is_cancelled() {
                return Ok(());
            }
            let chunk: Vec<u8> = self.pcm_pending.drain(..chunk_size).collect();
            if self.first_pcm_at.is_none() {
                self.first_pcm_at = Some(Instant::now());
            }

            // Reopen waveOut if stream output format changed (e.g. HE-AAC SBR switch).
            let need_reopen = self
                .wave
                .as_ref()
                .is_some_and(|w| w.sample_rate != sr || w.channels != ch);
            if need_reopen {
                self.wave = None;
                self.prebuffer.clear();
            }

            if self.wave.is_none() {
                self.prebuffer.push(chunk);
                let elapsed_ready = self
                    .first_pcm_at
                    .is_some_and(|t| t.elapsed() >= Duration::from_millis(500));
                if self.prebuffer.len() >= PREBUFFER_CHUNKS || elapsed_ready {
                    let mut player = WaveOutPlayer::open(sr, ch)?;
                    for queued in self.prebuffer.drain(..) {
                        player.write_chunk(&queued, cancel)?;
                    }
                    self.wave = Some(player);
                    if !self.reported_playing {
                        self.reported_playing = true;
                        on_event(AudioEvent::Playing {
                            generation: self.generation,
                        });
                        if self.title.is_some() {
                            on_event(AudioEvent::IcyTitle {
                                generation: self.generation,
                                title: self.title.clone(),
                            });
                        }
                    }
                }
            } else if let Some(player) = self.wave.as_mut() {
                player.write_chunk(&chunk, cancel)?;
            }
        }
        Ok(())
    }
}

fn run_http_decode_loop<F: Fn(AudioEvent)>(
    req: *mut c_void,
    url: &str,
    control: &StreamControl,
    on_event: &F,
) -> Result<(), String> {
    let cancel = &control.cancel;
    let icy_hdr = wide_null("Icy-MetaData: 1\r\n");
    unsafe {
        let _ =
            WinHttpAddRequestHeaders(req, &icy_hdr[..icy_hdr.len() - 1], WINHTTP_ADDREQ_FLAG_ADD);
        WinHttpSendRequest(req, None, None, 0, 0, 0)
            .map_err(|e| format!("HTTP connect failed: {e}"))?;
        WinHttpReceiveResponse(req, std::ptr::null_mut())
            .map_err(|e| format!("HTTP response failed: {e}"))?;
    }
    if cancel.is_cancelled() {
        return Ok(());
    }

    let mut status_code = 0u32;
    let mut status_len = size_of::<u32>() as u32;
    unsafe {
        if WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast::<c_void>()),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .is_ok()
            && !(200..300).contains(&status_code)
        {
            return Err(format!("HTTP status {status_code}"));
        }
    }

    let content_type =
        query_header_string(req, WINHTTP_QUERY_CONTENT_TYPE, None).unwrap_or_default();
    let metaint = query_header_string(req, WINHTTP_QUERY_CUSTOM, Some("icy-metaint"))
        .and_then(|s| s.trim().parse::<usize>().ok());

    let codec = StreamCodec::detect(&content_type, url);
    let mut demux = IcyDemuxer::new(metaint);
    let mut extractor = FrameExtractor::new(codec);
    // While buffering, the newest frames wait here; on promotion playback starts
    // from them, so the station is heard at once.
    let mut ring = FrameRing::new(prefetch::BUFFER_US);
    let mut playback: Option<Playback> = None;

    let mut net_chunk = [0u8; 4096];
    let mut audio_bytes = Vec::<u8>::with_capacity(8192);
    let mut last_title: Option<String> = None;

    while !cancel.is_cancelled() {
        let mut avail = 0u32;
        if unsafe { WinHttpQueryDataAvailable(req, &mut avail) }.is_err() {
            if cancel.is_cancelled() {
                return Ok(());
            }
            return Err("stream read failed".to_string());
        }
        if avail == 0 {
            if cancel.is_cancelled() {
                return Ok(());
            }
            return Err("stream ended unexpectedly".to_string());
        }

        let to_read = (avail as usize).min(net_chunk.len()) as u32;
        let mut read = 0u32;
        if unsafe {
            WinHttpReadData(
                req,
                net_chunk.as_mut_ptr().cast::<c_void>(),
                to_read,
                &mut read,
            )
        }
        .is_err()
            || read == 0
        {
            if cancel.is_cancelled() {
                return Ok(());
            }
            return Err("stream disconnected".to_string());
        }

        // Follow promotion to playback and demotion back to buffering.
        match (
            control.generation(),
            playback.as_ref().map(|p| p.generation),
        ) {
            (Some(generation), current) if current != Some(generation) => {
                let mut started = Playback::start(generation, codec, last_title.clone())?;
                for frame in ring.drain() {
                    started.feed(&frame, cancel, on_event)?;
                }
                playback = Some(started);
            }
            (None, Some(_)) => playback = None,
            _ => {}
        }

        audio_bytes.clear();
        let title_updates = demux.feed(&net_chunk[..read as usize], &mut audio_bytes);
        for title in title_updates {
            if title != last_title {
                last_title = title.clone();
                if let Some(p) = playback.as_mut() {
                    p.set_title(title, on_event);
                }
            }
        }

        extractor.push(&audio_bytes);
        while let Some(frame) = extractor.next_frame() {
            if cancel.is_cancelled() {
                return Ok(());
            }
            match playback.as_mut() {
                Some(p) => p.feed(&frame, cancel, on_event)?,
                None => ring.push(frame),
            }
        }
    }

    Ok(())
}

fn query_header_string(
    req: *mut c_void,
    query_flag: u32,
    custom_name: Option<&str>,
) -> Option<String> {
    let custom_w = custom_name.map(wide_null);
    let name_ptr = match &custom_w {
        Some(w) => PCWSTR(w.as_ptr()),
        None => PCWSTR::null(),
    };
    let mut buf = [0u16; 256];
    let mut byte_len = (buf.len() * 2) as u32;
    let ok = unsafe {
        WinHttpQueryHeaders(
            req,
            query_flag,
            name_ptr,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            &mut byte_len,
            std::ptr::null_mut(),
        )
        .is_ok()
    };
    if !ok || byte_len == 0 {
        return None;
    }
    let char_len = (byte_len as usize) / 2;
    Some(
        String::from_utf16_lossy(&buf[..char_len.min(buf.len())])
            .trim_end_matches('\0')
            .to_string(),
    )
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playing(events: &Mutex<Vec<AudioEvent>>) -> Vec<u64> {
        events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                AudioEvent::Playing { generation } => Some(*generation),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn dry_run_worker_starts_prefetched_stations_at_once() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let worker = AudioWorker::spawn(true, move |e| sink.lock().unwrap().push(e));

        // Prefetched: playing before the Stop queued right behind it is handled.
        worker.prefetch(vec!["a".into()]);
        worker.play(1, "a".into(), vec!["b".into()]);
        worker.stop();
        // Prefetched by the previous Play's set.
        worker.play(2, "b".into(), Vec::new());
        worker.stop();
        // Not prefetched (the last set was empty): still connecting when stopped.
        worker.play(3, "a".into(), Vec::new());
        worker.stop();
        drop(worker);
        assert_eq!(playing(&events), vec![1, 2]);
        assert!(events.lock().unwrap().iter().any(|e| matches!(
            e,
            AudioEvent::IcyTitle {
                generation: 1,
                title: Some(_)
            }
        )));

        // Without a Stop, an unprefetched station connects after the short delay.
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let worker = AudioWorker::spawn(true, move |e| sink.lock().unwrap().push(e));
        worker.play(7, "x".into(), Vec::new());
        thread::sleep(FAKE_CONNECT * 3);
        drop(worker);
        assert_eq!(playing(&events), vec![7]);
    }

    #[test]
    fn stream_control_promotes_only_a_live_buffering_stream() {
        let control = StreamControl::new(MODE_PREFETCH);
        assert_eq!(control.generation(), None);
        assert!(control.swap_mode(MODE_PREFETCH, 5));
        assert_eq!(control.generation(), Some(5));
        assert!(!control.swap_mode(MODE_PREFETCH, 6), "already playing");
        assert!(
            control.wait_unless_promoted(Duration::from_secs(5)),
            "returns at once"
        );
        assert!(control.swap_mode(5, MODE_PREFETCH));
        control.mode.store(MODE_DEAD, Ordering::Release);
        assert_eq!(control.generation(), None);
        assert!(
            !control.swap_mode(MODE_PREFETCH, 7),
            "a dead stream is not promoted"
        );
        control.cancel.cancel();
        assert!(!control.wait_unless_promoted(Duration::from_secs(5)));
    }
}
