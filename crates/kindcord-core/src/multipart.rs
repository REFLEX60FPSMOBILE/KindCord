//! Minimal `multipart/form-data` parser and serializer.
//!
//! Discord sends message and attachment uploads as multipart forms
//! (`payload_json` + `files[n]`). Plugins that rename uploads or rewrite the
//! message JSON inside a multipart request need to take the form apart and
//! put it back together unchanged apart from the fields they edit.

/// One part of a multipart form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// Header lines, exactly as sent (without the trailing CRLF).
    pub headers: Vec<String>,
    pub body: Vec<u8>,
}

impl Part {
    /// Value of a header, case-insensitive.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim()
                .eq_ignore_ascii_case(name)
                .then(|| value.trim())
        })
    }

    fn header_mut(&mut self, name: &str) -> Option<&mut String> {
        self.headers.iter_mut().find(|line| {
            line.split_once(':')
                .is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case(name))
        })
    }

    /// Field name from `Content-Disposition`, e.g. `payload_json` or `files[0]`.
    pub fn name(&self) -> Option<String> {
        let disposition = self.header("content-disposition")?;
        let start = disposition.find("name=\"")? + "name=\"".len();
        let rest = &disposition[start..];
        let end = rest.find('"')?;
        Some(rest[..end].to_string())
    }

    /// Filename from `Content-Disposition`, if this part is a file.
    pub fn filename(&self) -> Option<String> {
        let disposition = self.header("content-disposition")?;
        anchored_param(disposition, "filename")
    }

    /// Change the filename of a file part, keeping the rest of its header.
    pub fn set_filename(&mut self, new_name: &str) {
        let escaped = new_name.replace('\\', "\\\\").replace('"', "\\\"");
        if let Some(line) = self.header_mut("content-disposition") {
            let (key, value) = line.split_once(':').unwrap_or(("Content-Disposition", line));
            let replaced = replace_param(value, "filename", &escaped);
            *line = format!("{key}:{replaced}");
        }
    }
}

/// A parsed multipart form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Multipart {
    pub boundary: String,
    pub parts: Vec<Part>,
}

impl Multipart {
    /// Extract the boundary from a `Content-Type: multipart/form-data; boundary=...` value.
    pub fn boundary_from_content_type(content_type: &str) -> Option<String> {
        let (_, params) = split_header(content_type);
        let boundary = anchored_param(params, "boundary")?;
        (!boundary.is_empty()).then_some(boundary)
    }

    /// Parse a multipart body. Returns `None` if the body does not match the boundary.
    pub fn parse(content_type: &str, body: &[u8]) -> Option<Self> {
        let boundary = Self::boundary_from_content_type(content_type)?;
        let delimiter = format!("--{boundary}");
        let delimiter = delimiter.as_bytes();

        let first = find_bytes(body, delimiter, 0)?;
        let mut pos = first + delimiter.len();
        let mut parts = Vec::new();

        loop {
            // After a delimiter: `--` ends the form, otherwise expect CRLF.
            if body.get(pos..pos + 2) == Some(b"--") {
                break;
            }
            if body.get(pos..pos + 2) == Some(b"\r\n") {
                pos += 2;
            } else if body.get(pos..pos + 1) == Some(b"\n") {
                pos += 1;
            } else if pos >= body.len() {
                break;
            }
            let next = find_bytes(body, delimiter, pos)?;
            let mut end = next;
            // The CRLF before the delimiter belongs to the delimiter, not the body.
            if end >= pos + 2 && &body[end - 2..end] == b"\r\n" {
                end -= 2;
            } else if end >= pos + 1 && &body[end - 1..end] == b"\n" {
                end -= 1;
            }
            let chunk = &body[pos..end];
            let header_end = find_bytes(chunk, b"\r\n\r\n", 0);
            let (header_bytes, content) = match header_end {
                Some(idx) => (&chunk[..idx], &chunk[idx + 4..]),
                None => match find_bytes(chunk, b"\n\n", 0) {
                    Some(idx) => (&chunk[..idx], &chunk[idx + 2..]),
                    None => (chunk, &chunk[chunk.len()..]),
                },
            };
            let headers = String::from_utf8_lossy(header_bytes)
                .lines()
                .map(|line| line.trim_end_matches('\r').to_string())
                .filter(|line| !line.is_empty())
                .collect();
            parts.push(Part {
                headers,
                body: content.to_vec(),
            });
            pos = next + delimiter.len();
            if pos >= body.len() {
                break;
            }
        }

        Some(Self { boundary, parts })
    }

    /// Rebuild the multipart body.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for part in &self.parts {
            out.extend_from_slice(b"--");
            out.extend_from_slice(self.boundary.as_bytes());
            out.extend_from_slice(b"\r\n");
            for header in &part.headers {
                out.extend_from_slice(header.as_bytes());
                out.extend_from_slice(b"\r\n");
            }
            out.extend_from_slice(b"\r\n");
            out.extend_from_slice(&part.body);
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(b"--");
        out.extend_from_slice(self.boundary.as_bytes());
        out.extend_from_slice(b"--\r\n");
        out
    }

    /// Find the part with the given form field name.
    pub fn part(&self, name: &str) -> Option<&Part> {
        self.parts.iter().find(|part| part.name().as_deref() == Some(name))
    }

    /// Find the part with the given form field name, mutably.
    pub fn part_mut(&mut self, name: &str) -> Option<&mut Part> {
        self.parts
            .iter_mut()
            .find(|part| part.name().as_deref() == Some(name))
    }
}

/// Split `Value; a=b; c=d` into the main value and the parameters string.
fn split_header(value: &str) -> (&str, &str) {
    match value.find(';') {
        Some(idx) => (&value[..idx], &value[idx + 1..]),
        None => (value, ""),
    }
}

/// Look up a parameter in the parameters part of a header value.
fn anchored_param(params: &str, key: &str) -> Option<String> {
    for piece in params.split(';') {
        let Some((name, raw)) = piece.split_once('=') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case(key) {
            let trimmed = raw.trim();
            let unquoted = trimmed
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(trimmed);
            return Some(unquoted.replace("\\\"", "\"").replace("\\\\", "\\"));
        }
    }
    None
}

/// Replace (or add) a parameter inside the parameters part of a header value.
fn replace_param(params: &str, key: &str, new_value: &str) -> String {
    let mut pieces: Vec<String> = Vec::new();
    let mut replaced = false;
    for piece in params.split(';') {
        if piece.trim().is_empty() {
            continue;
        }
        let is_target = piece
            .split_once('=')
            .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case(key));
        if is_target {
            let name = piece.split_once('=').map(|(n, _)| n.trim()).unwrap_or(key);
            pieces.push(format!(" {name}=\"{new_value}\""));
            replaced = true;
        } else {
            pieces.push(piece.to_string());
        }
    }
    if !replaced {
        pieces.push(format!(" {key}=\"{new_value}\""));
    }
    pieces.join(";")
}

fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from > haystack.len() || needle.is_empty() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|pos| pos + from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> (String, Vec<u8>) {
        let ct = "multipart/form-data; boundary=----VencordRSBoundary".to_string();
        let body = concat!(
            "------VencordRSBoundary\r\n",
            "Content-Disposition: form-data; name=\"payload_json\"\r\n",
            "Content-Type: application/json\r\n",
            "\r\n",
            "{\"content\":\"hello\",\"attachments\":[{\"id\":0,\"filename\":\"cat.png\"}]}\r\n",
            "------VencordRSBoundary\r\n",
            "Content-Disposition: form-data; name=\"files[0]\"; filename=\"cat.png\"\r\n",
            "Content-Type: image/png\r\n",
            "\r\n",
            "PNGDATA\r\n",
            "------VencordRSBoundary--\r\n"
        );
        (ct, body.as_bytes().to_vec())
    }

    #[test]
    fn parses_and_serializes_roundtrip() {
        let (ct, body) = sample();
        let form = Multipart::parse(&ct, &body).expect("multipart parses");
        assert_eq!(form.parts.len(), 2);
        assert_eq!(form.parts[0].name().as_deref(), Some("payload_json"));
        assert_eq!(form.parts[1].name().as_deref(), Some("files[0]"));
        assert_eq!(form.parts[1].filename().as_deref(), Some("cat.png"));
        assert_eq!(form.parts[1].body, b"PNGDATA");
        assert_eq!(form.to_bytes(), body);
    }

    #[test]
    fn renames_file_part_and_keeps_other_params() {
        let (ct, body) = sample();
        let mut form = Multipart::parse(&ct, &body).unwrap();
        let file = form.part_mut("files[0]").unwrap();
        file.set_filename("xyz1234.png");
        let bytes = form.to_bytes();
        let reparsed = Multipart::parse(&ct, &bytes).unwrap();
        let file = reparsed.part("files[0]").unwrap();
        assert_eq!(file.filename().as_deref(), Some("xyz1234.png"));
        assert_eq!(file.name().as_deref(), Some("files[0]"));
        assert_eq!(file.body, b"PNGDATA");
    }

    #[test]
    fn rejects_missing_boundary() {
        assert!(Multipart::parse("multipart/form-data", b"nope").is_none());
    }
}
