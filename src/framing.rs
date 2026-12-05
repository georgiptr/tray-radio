#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamCodec {
    Aac,
    Mp3,
}

impl StreamCodec {
    pub fn detect(content_type: &str, url: &str) -> Self {
        let ct = content_type.to_ascii_lowercase();
        if ct.contains("aac") {
            return Self::Aac;
        }
        if ct.contains("mpeg") || ct.contains("mp3") {
            return Self::Mp3;
        }
        let lower_url = url.to_ascii_lowercase();
        if lower_url.contains(".aac") || lower_url.contains("aac_") {
            Self::Aac
        } else {
            Self::Mp3
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFrame {
    pub data: Vec<u8>,
    pub sample_rate: u32,
    pub channels: u32,
    /// PCM samples per channel the frame decodes to (at `sample_rate`).
    pub samples: u32,
}

impl AudioFrame {
    /// Playing time of the frame in microseconds.
    pub fn duration_us(&self) -> u64 {
        u64::from(self.samples) * 1_000_000 / u64::from(self.sample_rate.max(1))
    }
}

/// The newest frames of a stream up to a playing time (`PURE_CORE`): a prefetched
/// station keeps its last few seconds here, so playback can start from them at once.
#[derive(Debug)]
pub struct FrameRing {
    frames: std::collections::VecDeque<AudioFrame>,
    held_us: u64,
    capacity_us: u64,
}

impl FrameRing {
    pub fn new(capacity_us: u64) -> Self {
        Self {
            frames: std::collections::VecDeque::new(),
            held_us: 0,
            capacity_us,
        }
    }

    /// Adds a frame, dropping the oldest ones beyond the capacity.
    pub fn push(&mut self, frame: AudioFrame) {
        self.held_us += frame.duration_us();
        self.frames.push_back(frame);
        while self.held_us > self.capacity_us {
            let Some(old) = self.frames.pop_front() else {
                break;
            };
            self.held_us -= old.duration_us();
        }
    }

    /// Playing time held, in microseconds.
    #[cfg(test)]
    pub fn held_us(&self) -> u64 {
        self.held_us
    }

    /// Takes all frames, oldest first, leaving the ring empty.
    pub fn drain(&mut self) -> impl Iterator<Item = AudioFrame> + '_ {
        self.held_us = 0;
        self.frames.drain(..)
    }
}

/// Pure ADTS (AAC / HE-AAC) and MPEG Layer III (MP3) frame extractor (`PURE_CORE`).
#[derive(Debug)]
pub struct FrameExtractor {
    codec: StreamCodec,
    buf: Vec<u8>,
}

impl FrameExtractor {
    pub fn new(codec: StreamCodec) -> Self {
        Self {
            codec,
            buf: Vec::with_capacity(32 * 1024),
        }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn next_frame(&mut self) -> Option<AudioFrame> {
        match self.codec {
            StreamCodec::Aac => next_adts_frame(&mut self.buf),
            StreamCodec::Mp3 => next_mp3_frame(&mut self.buf),
        }
    }
}

fn next_adts_frame(buf: &mut Vec<u8>) -> Option<AudioFrame> {
    const SR_TABLE: [u32; 16] = [
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350, 0,
        0, 0,
    ];

    let mut i = 0usize;
    while i + 7 <= buf.len() {
        if buf[i] == 0xFF && (buf[i + 1] & 0xF6) == 0xF0 {
            let sr_idx = ((buf[i + 2] >> 2) & 0x0F) as usize;
            let channels = (((buf[i + 2] & 0x01) << 2) | (buf[i + 3] >> 6)) as u32;
            let frame_len = (((buf[i + 3] & 0x03) as usize) << 11)
                | ((buf[i + 4] as usize) << 3)
                | ((buf[i + 5] >> 5) as usize);
            let sample_rate = SR_TABLE[sr_idx];
            if frame_len >= 7 && sample_rate > 0 && channels > 0 {
                if i + frame_len <= buf.len() {
                    let data = buf[i..i + frame_len].to_vec();
                    buf.drain(..i + frame_len);
                    return Some(AudioFrame {
                        data,
                        sample_rate,
                        channels,
                        // An ADTS frame holds one raw data block of 1024 samples.
                        samples: 1024,
                    });
                }
                if i > 0 {
                    buf.drain(..i);
                }
                return None;
            }
        }
        i += 1;
    }
    if buf.len() > 6 {
        let drop_n = buf.len() - 6;
        buf.drain(..drop_n);
    }
    None
}

fn next_mp3_frame(buf: &mut Vec<u8>) -> Option<AudioFrame> {
    const BR_V1_L3: [u32; 16] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
    ];
    const BR_V2_L3: [u32; 16] = [
        0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
    ];
    const SR_V1: [u32; 4] = [44100, 48000, 32000, 0];
    const SR_V2: [u32; 4] = [22050, 24000, 16000, 0];
    const SR_V25: [u32; 4] = [11025, 12000, 8000, 0];

    let mut i = 0usize;
    while i + 4 <= buf.len() {
        // Skip ID3v2 header if present at stream start.
        if i + 10 <= buf.len() && &buf[i..i + 3] == b"ID3" {
            let tag_size = ((buf[i + 6] as usize & 0x7F) << 21)
                | ((buf[i + 7] as usize & 0x7F) << 14)
                | ((buf[i + 8] as usize & 0x7F) << 7)
                | (buf[i + 9] as usize & 0x7F);
            let total = 10 + tag_size;
            if i + total <= buf.len() {
                buf.drain(..i + total);
                i = 0;
                continue;
            }
            if i > 0 {
                buf.drain(..i);
            }
            return None;
        }

        if buf[i] == 0xFF && (buf[i + 1] & 0xE0) == 0xE0 {
            let ver = (buf[i + 1] >> 3) & 0x03;
            let layer = (buf[i + 1] >> 1) & 0x03;
            let br_idx = ((buf[i + 2] >> 4) & 0x0F) as usize;
            let sr_idx = ((buf[i + 2] >> 2) & 0x03) as usize;
            let pad = ((buf[i + 2] >> 1) & 0x01) as usize;
            let ch_mode = (buf[i + 3] >> 6) & 0x03;

            if ver != 1 && layer == 1 {
                let (bitrate_kbps, sample_rate, coef) = match ver {
                    3 => (BR_V1_L3[br_idx], SR_V1[sr_idx], 144usize),
                    2 => (BR_V2_L3[br_idx], SR_V2[sr_idx], 72usize),
                    0 => (BR_V2_L3[br_idx], SR_V25[sr_idx], 72usize),
                    _ => (0, 0, 0),
                };
                if bitrate_kbps > 0 && sample_rate > 0 {
                    let frame_len =
                        (coef * (bitrate_kbps as usize * 1000) / sample_rate as usize) + pad;
                    let channels = if ch_mode == 3 { 1 } else { 2 };
                    if frame_len >= 4 {
                        if i + frame_len <= buf.len() {
                            let data = buf[i..i + frame_len].to_vec();
                            buf.drain(..i + frame_len);
                            return Some(AudioFrame {
                                data,
                                sample_rate,
                                channels,
                                // MPEG-1 Layer III: 1152 samples; MPEG-2/2.5: 576.
                                samples: if ver == 3 { 1152 } else { 576 },
                            });
                        }
                        if i > 0 {
                            buf.drain(..i);
                        }
                        return None;
                    }
                }
            }
        }
        i += 1;
    }
    if buf.len() > 10 {
        let drop_n = buf.len() - 10;
        buf.drain(..drop_n);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_adts_frame(sr_idx: u8, channels: u8, payload_len: usize) -> Vec<u8> {
        let frame_len = 7 + payload_len;
        let mut f = vec![0u8; frame_len];
        f[0] = 0xFF;
        f[1] = 0xF1; // MPEG-4 ADTS, no CRC
        f[2] = (1 << 6) | ((sr_idx & 0x0F) << 2) | ((channels >> 2) & 0x01);
        f[3] = ((channels & 0x03) << 6) | (((frame_len >> 11) & 0x03) as u8);
        f[4] = ((frame_len >> 3) & 0xFF) as u8;
        f[5] = (((frame_len & 0x07) << 5) as u8) | 0x1F;
        f[6] = 0xFC;
        f
    }

    fn make_mp3_v1_128k_44100_stereo() -> Vec<u8> {
        // MPEG-1 (3), Layer III (1), 128 kbps (idx 9), 44100 Hz (idx 0), pad=0, stereo (0)
        // frame_len = 144 * 128000 / 44100 = 417 bytes
        let mut f = vec![0u8; 417];
        f[0] = 0xFF;
        f[1] = 0xFB;
        f[2] = 0x90;
        f[3] = 0x00;
        f
    }

    #[test]
    fn frame_ring_keeps_the_newest_frames_up_to_its_capacity() {
        let frame = |tag: u8| AudioFrame {
            data: vec![tag],
            sample_rate: 48000,
            channels: 2,
            samples: 1152, // 24 ms
        };
        assert_eq!(frame(0).duration_us(), 24_000);
        let mut ring = FrameRing::new(100_000);
        for tag in 0..10 {
            ring.push(frame(tag));
        }
        assert_eq!(ring.held_us(), 96_000, "four 24 ms frames fit in 100 ms");
        let tags: Vec<u8> = ring.drain().map(|f| f.data[0]).collect();
        assert_eq!(tags, vec![6, 7, 8, 9], "oldest dropped, order kept");
        assert_eq!(ring.held_us(), 0);
        assert_eq!(ring.drain().count(), 0);

        // A frame longer than the capacity is not kept.
        let mut tiny = FrameRing::new(1_000);
        tiny.push(frame(1));
        assert_eq!((tiny.held_us(), tiny.drain().count()), (0, 0));
    }

    #[test]
    fn detects_codec_from_content_type_and_url() {
        assert_eq!(
            StreamCodec::detect("audio/aac", "http://x/s"),
            StreamCodec::Aac
        );
        assert_eq!(
            StreamCodec::detect("audio/aacp", "http://x/s"),
            StreamCodec::Aac
        );
        assert_eq!(
            StreamCodec::detect("audio/mpeg", "http://x/s.aac"),
            StreamCodec::Mp3
        );
        assert_eq!(
            StreamCodec::detect("", "https://host/stream.aac?x=1"),
            StreamCodec::Aac
        );
        assert_eq!(
            StreamCodec::detect("", "https://host/stream"),
            StreamCodec::Mp3
        );
    }

    #[test]
    fn extracts_adts_frames_with_resync_and_partial_buffering() {
        let mut ex = FrameExtractor::new(StreamCodec::Aac);
        let frame = make_adts_frame(4, 2, 10); // 44100 Hz, 2 ch, 17 bytes total
        ex.push(&[0x00, 0x12, 0x34]); // leading junk
        ex.push(&frame[..10]); // partial frame
        assert!(ex.next_frame().is_none());

        ex.push(&frame[10..]);
        let got = ex.next_frame().expect("expected complete ADTS frame");
        assert_eq!(got.sample_rate, 44100);
        assert_eq!(got.channels, 2);
        assert_eq!(got.samples, 1024);
        assert_eq!(got.data, frame);

        // Unmatched noise is bounded and drained.
        ex.push(&[0x11; 32]);
        assert!(ex.next_frame().is_none());
    }

    #[test]
    fn extracts_mp3_frames_and_skips_id3v2_tags() {
        let mut ex = FrameExtractor::new(StreamCodec::Mp3);
        // 10-byte ID3v2 header + 4-byte tag body
        let id3 = [b'I', b'D', b'3', 3, 0, 0, 0, 0, 0, 4, 1, 2, 3, 4];
        let mp3 = make_mp3_v1_128k_44100_stereo();
        // Partial ID3v2 waits cleanly
        ex.push(&[0x01, 0x02]);
        ex.push(&id3[..12]);
        assert!(ex.next_frame().is_none());

        ex.push(&id3[12..]);
        ex.push(&mp3[..100]);
        assert!(ex.next_frame().is_none());

        ex.push(&mp3[100..]);
        let got = ex.next_frame().expect("expected complete MP3 frame");
        assert_eq!(got.sample_rate, 44100);
        assert_eq!(got.channels, 2);
        assert_eq!(got.data.len(), 417);
        assert_eq!(got.samples, 1152);

        // MPEG-2 mono 64kbps 22050Hz (ver=2, layer=1, br_idx=8, sr_idx=0, pad=0, ch_mode=3)
        // frame_len = 72 * 64000 / 22050 = 208
        let mut m2 = vec![0u8; 208];
        m2[0] = 0xFF;
        m2[1] = 0xF3;
        m2[2] = 0x80;
        m2[3] = 0xC0;
        ex.push(&m2);
        let got2 = ex.next_frame().expect("expected MPEG-2 frame");
        assert_eq!(got2.sample_rate, 22050);
        assert_eq!(got2.channels, 1);
        assert_eq!(got2.samples, 576);

        // MPEG-2.5 8kbps 11025Hz (ver=0, layer=1, br_idx=1, sr_idx=0) -> 72*8000/11025 = 52
        let mut m25 = vec![0u8; 52];
        m25[0] = 0xFF;
        m25[1] = 0xE3;
        m25[2] = 0x10;
        m25[3] = 0x00;
        ex.push(&m25);
        let got25 = ex.next_frame().expect("expected MPEG-2.5 frame");
        assert_eq!(got25.sample_rate, 11025);
        assert_eq!(got25.channels, 2);

        // Trailing garbage is trimmed cleanly.
        ex.push(&[0x55; 32]);
        assert!(ex.next_frame().is_none());
    }
}
