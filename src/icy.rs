/// Extracts `StreamTitle='...';` from an ICY metadata block.
pub fn parse_stream_title(meta_bytes: &[u8]) -> Option<String> {
    let trimmed_nul = match meta_bytes.iter().position(|&b| b == 0) {
        Some(pos) => &meta_bytes[..pos],
        None => meta_bytes,
    };
    let text = String::from_utf8_lossy(trimmed_nul);
    let marker = "StreamTitle='";
    let start = text.find(marker)? + marker.len();
    let rest = &text[start..];
    let end = rest.find("';").or_else(|| rest.rfind('\''))?;
    let title = rest[..end].trim();
    if title.is_empty() {
        None
    } else {
        Some(title.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DemuxState {
    Passthrough,
    Audio { remaining: usize },
    MetaLength,
    MetaBody { remaining: usize },
}

/// Streaming ICY metadata demultiplexer (`PURE_CORE`, `EXPLICIT_STATE`).
/// Strips inline `icy-metaint` metadata blocks out of an HTTP audio stream and
/// returns parsed `StreamTitle` updates while forwarding pure audio bytes.
#[derive(Debug)]
pub struct IcyDemuxer {
    metaint: usize,
    state: DemuxState,
    meta_buf: Vec<u8>,
}

impl IcyDemuxer {
    pub fn new(metaint: Option<usize>) -> Self {
        match metaint.filter(|&n| n > 0) {
            Some(n) => Self {
                metaint: n,
                state: DemuxState::Audio { remaining: n },
                meta_buf: Vec::new(),
            },
            None => Self {
                metaint: 0,
                state: DemuxState::Passthrough,
                meta_buf: Vec::new(),
            },
        }
    }

    /// Feeds incoming HTTP body bytes, appending pure audio bytes to `audio_out`
    /// and returning any non-empty metadata block's parsed `StreamTitle` (even if
    /// `None` when a non-empty block clears/omits the title).
    pub fn feed(&mut self, mut input: &[u8], audio_out: &mut Vec<u8>) -> Vec<Option<String>> {
        let mut updates = Vec::new();
        while !input.is_empty() {
            match self.state {
                DemuxState::Passthrough => {
                    audio_out.extend_from_slice(input);
                    break;
                }
                DemuxState::Audio { remaining } => {
                    let take = remaining.min(input.len());
                    audio_out.extend_from_slice(&input[..take]);
                    input = &input[take..];
                    if take == remaining {
                        self.state = DemuxState::MetaLength;
                    } else {
                        self.state = DemuxState::Audio {
                            remaining: remaining - take,
                        };
                    }
                }
                DemuxState::MetaLength => {
                    let meta_len = (input[0] as usize) * 16;
                    input = &input[1..];
                    if meta_len == 0 {
                        self.state = DemuxState::Audio {
                            remaining: self.metaint,
                        };
                    } else {
                        self.meta_buf.clear();
                        self.meta_buf.reserve(meta_len);
                        self.state = DemuxState::MetaBody {
                            remaining: meta_len,
                        };
                    }
                }
                DemuxState::MetaBody { remaining } => {
                    let take = remaining.min(input.len());
                    self.meta_buf.extend_from_slice(&input[..take]);
                    input = &input[take..];
                    if take == remaining {
                        updates.push(parse_stream_title(&self.meta_buf));
                        self.meta_buf.clear();
                        self.state = DemuxState::Audio {
                            remaining: self.metaint,
                        };
                    } else {
                        self.state = DemuxState::MetaBody {
                            remaining: remaining - take,
                        };
                    }
                }
            }
        }
        updates
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_and_trailing_nul_stream_titles() {
        let block = b"StreamTitle='ALEXIA - Uh La La La';StreamUrl='';\0\0\0";
        assert_eq!(
            parse_stream_title(block),
            Some("ALEXIA - Uh La La La".to_string())
        );

        let apostrophe = b"StreamTitle='Guns N' Roses - Welcome';\0";
        assert_eq!(
            parse_stream_title(apostrophe),
            Some("Guns N' Roses - Welcome".to_string())
        );
    }

    #[test]
    fn returns_none_for_empty_or_missing_stream_title() {
        assert_eq!(parse_stream_title(b"StreamTitle='';\0"), None);
        assert_eq!(parse_stream_title(b"StreamTitle='   ';"), None);
        assert_eq!(parse_stream_title(b"OtherField='abc';"), None);
        assert_eq!(parse_stream_title(b""), None);
    }

    #[test]
    fn demuxer_passes_through_without_metaint() {
        let mut demux = IcyDemuxer::new(None);
        let mut audio = Vec::new();
        let updates = demux.feed(b"abcdef", &mut audio);
        assert_eq!(audio, b"abcdef");
        assert!(updates.is_empty());

        let mut zero_demux = IcyDemuxer::new(Some(0));
        audio.clear();
        assert!(zero_demux.feed(b"1234", &mut audio).is_empty());
        assert_eq!(audio, b"1234");
    }

    #[test]
    fn demuxer_strips_inline_metadata_across_arbitrary_chunk_splits() {
        let mut wire = Vec::new();
        wire.extend_from_slice(&[1, 2, 3, 4]);
        wire.push(2); // 32 bytes metadata
        let mut meta = b"StreamTitle='Track One';".to_vec();
        meta.resize(32, 0);
        wire.extend_from_slice(&meta);
        wire.extend_from_slice(&[5, 6, 7, 8]);
        wire.push(0); // empty metadata block
        wire.extend_from_slice(&[9, 10]);

        // Feed 1 byte at a time to stress every state transition.
        let mut demux = IcyDemuxer::new(Some(4));
        let mut audio = Vec::new();
        let mut titles = Vec::new();
        for b in &wire {
            titles.extend(demux.feed(std::slice::from_ref(b), &mut audio));
        }
        assert_eq!(audio, vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        assert_eq!(titles, vec![Some("Track One".to_string())]);
    }
}
