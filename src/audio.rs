use std::ffi::c_void;
use std::mem::{ManuallyDrop, size_of};
use std::sync::atomic::{AtomicBool, Ordering};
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

use crate::framing::{FrameExtractor, StreamCodec};
use crate::icy::IcyDemuxer;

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
}

enum AudioCommand {
    Play { url: String, generation: u64 },
    Stop,
    Shutdown,
}

/// Single-owner audio worker (`SINGLE_OWNER`, `BOUNDED_BACKGROUND_WORK`).
/// Streams over WinHTTP with inline ICY metadata, decodes MP3/AAC/AAC+ via
/// Media Foundation MFTs, and plays PCM via Win32 `waveOut`.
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

    pub fn play(&self, generation: u64, url: String) {
        let _ = self.tx.send(AudioCommand::Play { url, generation });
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

fn run_fake_loop<F: Fn(AudioEvent)>(rx: Receiver<AudioCommand>, on_event: &F) {
    while let Ok(cmd) = rx.recv() {
        match cmd {
            AudioCommand::Play { generation, .. } => {
                match rx.recv_timeout(Duration::from_millis(120)) {
                    Ok(AudioCommand::Shutdown) => break,
                    Ok(AudioCommand::Stop) => continue,
                    Ok(AudioCommand::Play { generation: g2, .. }) => {
                        on_event(AudioEvent::Playing { generation: g2 });
                        on_event(AudioEvent::IcyTitle {
                            generation: g2,
                            title: Some("Dev Synth - Simulated Stream".to_string()),
                        });
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        on_event(AudioEvent::Playing { generation });
                        on_event(AudioEvent::IcyTitle {
                            generation,
                            title: Some("Dev Synth - Simulated Stream".to_string()),
                        });
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            AudioCommand::Stop => {}
            AudioCommand::Shutdown => break,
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

struct ActiveStream {
    cancel: Arc<CancelToken>,
    join: Option<JoinHandle<()>>,
}

impl ActiveStream {
    fn stop(mut self) {
        self.cancel.cancel();
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ActiveStream {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

fn run_controller_loop<F>(rx: Receiver<AudioCommand>, on_event: Arc<F>)
where
    F: Fn(AudioEvent) + Send + Sync + 'static,
{
    let mut active: Option<ActiveStream> = None;

    while let Ok(cmd) = rx.recv() {
        match cmd {
            AudioCommand::Play { url, generation } => {
                if let Some(prev) = active.take() {
                    prev.stop();
                }
                let cancel = Arc::new(CancelToken::new());
                let cancel_worker = Arc::clone(&cancel);
                let cb = Arc::clone(&on_event);
                let join = thread::Builder::new()
                    .name("tray-radio-stream".to_string())
                    .spawn(move || {
                        if let Err(reason) = stream_and_play(&url, generation, &cancel_worker, &*cb)
                            && !cancel_worker.is_cancelled()
                        {
                            cb(AudioEvent::Error { generation, reason });
                        }
                    })
                    .ok();
                if join.is_some() {
                    active = Some(ActiveStream { cancel, join });
                } else {
                    on_event(AudioEvent::Error {
                        generation,
                        reason: "failed to spawn stream thread".to_string(),
                    });
                }
            }
            AudioCommand::Stop => {
                if let Some(prev) = active.take() {
                    prev.stop();
                }
            }
            AudioCommand::Shutdown => {
                if let Some(prev) = active.take() {
                    prev.stop();
                }
                break;
            }
        }
    }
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

fn stream_and_play<F: Fn(AudioEvent)>(
    url: &str,
    generation: u64,
    cancel: &CancelToken,
    on_event: &F,
) -> Result<(), String> {
    let _guard = ComMfGuard::init()?;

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

    let result = run_http_decode_loop(req_raw, url, generation, cancel, on_event);

    if let Some(h) = cancel.clear_request() {
        unsafe {
            let _ = WinHttpCloseHandle(h);
        }
    }
    result
}

fn run_http_decode_loop<F: Fn(AudioEvent)>(
    req: *mut c_void,
    url: &str,
    generation: u64,
    cancel: &CancelToken,
    on_event: &F,
) -> Result<(), String> {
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
    let mut decoder: Option<MfAudioDecoder> = None;
    let mut wave: Option<WaveOutPlayer> = None;

    let mut net_chunk = [0u8; 4096];
    let mut audio_bytes = Vec::<u8>::with_capacity(8192);
    let mut pcm_pending = Vec::<u8>::with_capacity(64 * 1024);
    let mut prebuffer: Vec<Vec<u8>> = Vec::with_capacity(PREBUFFER_CHUNKS);
    let mut first_pcm_at: Option<Instant> = None;
    let mut reported_playing = false;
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

        audio_bytes.clear();
        let title_updates = demux.feed(&net_chunk[..read as usize], &mut audio_bytes);
        for title in title_updates {
            if title != last_title {
                last_title = title.clone();
                on_event(AudioEvent::IcyTitle { generation, title });
            }
        }

        extractor.push(&audio_bytes);
        while let Some(frame) = extractor.next_frame() {
            if cancel.is_cancelled() {
                return Ok(());
            }
            let dec = match decoder.as_mut() {
                Some(d) => d,
                None => {
                    let d = MfAudioDecoder::new(codec, frame.sample_rate, frame.channels)?;
                    decoder.insert(d)
                }
            };
            dec.decode_frame(&frame.data, &mut pcm_pending)?;

            let sr = dec.sample_rate;
            let ch = dec.channels;
            let block_align = (ch * 2) as usize;
            let chunk_size = (((sr * ch * 2) / 10) as usize / block_align).max(1) * block_align;

            while pcm_pending.len() >= chunk_size {
                let chunk: Vec<u8> = pcm_pending.drain(..chunk_size).collect();
                if first_pcm_at.is_none() {
                    first_pcm_at = Some(Instant::now());
                }

                // Reopen waveOut if stream output format changed (e.g. HE-AAC SBR switch).
                let need_reopen = wave
                    .as_ref()
                    .is_some_and(|w| w.sample_rate != sr || w.channels != ch);
                if need_reopen {
                    wave = None;
                    prebuffer.clear();
                }

                if wave.is_none() {
                    prebuffer.push(chunk);
                    let elapsed_ready =
                        first_pcm_at.is_some_and(|t| t.elapsed() >= Duration::from_millis(500));
                    if prebuffer.len() >= PREBUFFER_CHUNKS || elapsed_ready {
                        let mut player = WaveOutPlayer::open(sr, ch)?;
                        for queued in prebuffer.drain(..) {
                            player.write_chunk(&queued, cancel)?;
                        }
                        wave = Some(player);
                        if !reported_playing {
                            reported_playing = true;
                            on_event(AudioEvent::Playing { generation });
                        }
                    }
                } else if let Some(player) = wave.as_mut() {
                    player.write_chunk(&chunk, cancel)?;
                }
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
