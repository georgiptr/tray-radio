#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Station {
    pub name: String,
    pub url: String,
}

/// Parses standard M3U / Extended M3U text into radio stations.
///
/// Supports `#EXTINF:<duration>,<Friendly Name>` entries as well as bare HTTP(S) URLs
/// (deriving a clean fallback display name from the URL). Blank lines, `#EXTM3U`, and
/// other `#` comments are ignored.
pub fn parse_m3u(content: &str) -> Vec<Station> {
    let trimmed_bom = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut stations = Vec::new();
    let mut pending_name: Option<String> = None;

    for raw_line in trimmed_bom.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = strip_prefix_ignore_ascii_case(line, "#EXTINF:") {
            pending_name = rest
                .split_once(',')
                .map(|(_, title)| title.trim())
                .filter(|t| !t.is_empty())
                .map(ToOwned::to_owned);
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        if is_supported_stream_url(line) {
            let name = pending_name
                .take()
                .unwrap_or_else(|| fallback_name_from_url(line));
            stations.push(Station {
                name,
                url: line.to_string(),
            });
        } else {
            pending_name = None;
        }
    }

    stations
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s.is_char_boundary(prefix.len()) {
        let (head, tail) = s.split_at(prefix.len());
        if head.eq_ignore_ascii_case(prefix) {
            return Some(tail);
        }
    }
    None
}

pub fn is_supported_stream_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://")) && url.len() > 10
}

pub fn fallback_name_from_url(url: &str) -> String {
    let without_scheme = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    let without_query = without_scheme
        .split_once('?')
        .map(|(head, _)| head)
        .unwrap_or(without_scheme);
    let (host_port, path) = match without_query.split_once('/') {
        Some((h, p)) => (h, p),
        None => (without_query, ""),
    };

    let candidate_segment = path
        .split('/')
        .rev()
        .find(|seg| {
            let s = seg.trim();
            !s.is_empty() && s != ";" && !s.eq_ignore_ascii_case("stream")
        })
        .map(|seg| {
            let base = seg
                .strip_suffix(".aac")
                .or_else(|| seg.strip_suffix(".mp3"))
                .or_else(|| seg.strip_suffix(".m3u8"))
                .unwrap_or(seg);
            base.replace(['_', '-'], " ").trim().to_string()
        })
        .filter(|s| !s.is_empty());

    match candidate_segment {
        Some(seg) => seg,
        None => host_port.split(':').next().unwrap_or(host_port).to_string(),
    }
}

pub fn default_sample_m3u() -> &'static str {
    "#EXTM3U\r\n\
     # Add your radio stations below using #EXTINF:-1,Station Name followed by the stream URL.\r\n\
     #EXTINF:-1,SomaFM Groove Salad\r\n\
     https://ice1.somafm.com/groovesalad-128-mp3\r\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_extended_m3u_and_bare_urls_with_bom_and_comments() {
        let input = "\u{feff}#EXTM3U\r\n\
            # A comment\r\n\
            #EXTINF:-1,Jazz Station\r\n\
            https://radio.example.com/live/JAZZ_HQ.aac?dist=DESKTOP\r\n\
            \r\n\
            http://192.0.2.10:8000/rock\r\n\
            http://198.51.100.25:8020/;?1634106082073\r\n\
            https://stream.example.net:8016/stream/stream\r\n\
            ftp://ignored.example/file\r\n";

        let stations = parse_m3u(input);
        assert_eq!(stations.len(), 4);
        assert_eq!(stations[0].name, "Jazz Station");
        assert_eq!(stations[1].name, "rock");
        assert_eq!(stations[2].name, "198.51.100.25");
        assert_eq!(stations[3].name, "stream.example.net");
    }

    #[test]
    fn extinf_without_name_falls_back_to_url_and_non_url_clears_pending() {
        let input = "#extinf:-1,   \n\
            https://radio.example.com/jazz-90s.aac?dist=DESKTOP\n\
            #EXTINF:-1,Orphan Name\n\
            not-a-url\n\
            https://radio.example.org/classic\n";

        let stations = parse_m3u(input);
        assert_eq!(stations.len(), 2);
        assert_eq!(stations[0].name, "jazz 90s");
        assert_eq!(stations[1].name, "classic");
    }

    #[test]
    fn default_sample_parses_to_one_station() {
        let stations = parse_m3u(default_sample_m3u());
        assert_eq!(stations.len(), 1);
        assert_eq!(stations[0].name, "SomaFM Groove Salad");
    }
}
