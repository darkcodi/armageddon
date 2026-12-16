//! Reading a push's body (SPEC §3, §18): JSON, plain or gzip, at most 8 MiB after
//! decompression, counted while reading. A small gzip that would inflate past the limit costs
//! at most the limit and one step of the decoder, then gets 413.

use std::io::{self, Write};

use armageddon_proto::limits::MAX_PUSH_BODY_BYTES;
use axum::body::Body;
use axum::http::{HeaderMap, header};
use flate2::write::GzDecoder;
use http_body_util::BodyExt;
use tokio::time::Instant;

use super::error::ApiError;

/// How much a gzip body may be before inflating: the limit, and room for gzip's framing of a
/// body that doesn't compress.
const MAX_COMPRESSED: usize = MAX_PUSH_BODY_BYTES + 64 * 1024;

/// A body that was refused, and how many bytes the daemon held or was offered after
/// decompression when it stopped.
#[derive(Debug)]
pub struct Refusal {
    pub error: ApiError,
    pub inflated: usize,
}

impl From<ApiError> for Refusal {
    fn from(error: ApiError) -> Self {
        Self { error, inflated: 0 }
    }
}

/// A body read whole.
#[derive(Debug)]
pub struct Read {
    pub bytes: Vec<u8>,
}

/// Reads the body after checking its type, encoding and declared length; it must arrive by
/// `deadline`.
pub async fn read(headers: &HeaderMap, body: Body, deadline: Instant) -> Result<Read, Refusal> {
    check_type(headers)?;
    let encoding = encoding(headers)?;
    if let Some(length) = declared_length(headers) {
        let limit = match encoding {
            Encoding::Plain => MAX_PUSH_BODY_BYTES,
            Encoding::Gzip => MAX_COMPRESSED,
        };
        if length > limit {
            return Err(too_large().into());
        }
    }
    let mut inflate = Inflate::new(encoding, MAX_PUSH_BODY_BYTES);
    let mut body = body;
    loop {
        let frame = match tokio::time::timeout_at(deadline, body.frame()).await {
            Err(_) => {
                return Err(Refusal {
                    error: ApiError::unavailable("the body didn't arrive in time; send it again"),
                    inflated: inflate.offered(),
                });
            }
            Ok(None) => break,
            Ok(Some(Err(e))) => {
                return Err(Refusal {
                    error: ApiError::invalid_json(format!("the body couldn't be read: {e}")),
                    inflated: inflate.offered(),
                });
            }
            Ok(Some(Ok(frame))) => frame,
        };
        if let Ok(data) = frame.into_data() {
            inflate.push(&data).map_err(|e| inflate.refuse(e))?;
        }
    }
    let offered = inflate.offered();
    inflate
        .finish()
        .map(|bytes| Read { bytes })
        .map_err(|e| Refusal {
            error: e.into_api(),
            inflated: offered,
        })
}

fn too_large() -> ApiError {
    ApiError::too_large(format!(
        "the body is over {} MiB after decompression (SPEC §18)",
        MAX_PUSH_BODY_BYTES / (1024 * 1024)
    ))
}

/// `application/json`, with any parameters, or no Content-Type at all.
fn check_type(headers: &HeaderMap) -> Result<(), ApiError> {
    let Some(value) = headers.get(header::CONTENT_TYPE) else {
        return Ok(());
    };
    let mime = value.to_str().unwrap_or("");
    let essence = mime.split(';').next().unwrap_or("").trim();
    if essence.eq_ignore_ascii_case("application/json") {
        Ok(())
    } else {
        Err(ApiError::invalid_json(
            "the body is JSON: send Content-Type: application/json",
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Plain,
    Gzip,
}

/// What Content-Encoding says: nothing or `identity` is plain, `gzip` is gzip, and anything
/// else, or more than one coding, is refused.
fn encoding(headers: &HeaderMap) -> Result<Encoding, ApiError> {
    let mut codings = Vec::new();
    for value in headers.get_all(header::CONTENT_ENCODING) {
        let value = value
            .to_str()
            .map_err(|_| unsupported("an unreadable value"))?;
        for coding in value.split(',').map(str::trim).filter(|c| !c.is_empty()) {
            if !coding.eq_ignore_ascii_case("identity") {
                codings.push(coding.to_ascii_lowercase());
            }
        }
    }
    match codings.as_slice() {
        [] => Ok(Encoding::Plain),
        [one] if one == "gzip" || one == "x-gzip" => Ok(Encoding::Gzip),
        other => Err(unsupported(&other.join(", "))),
    }
}

fn unsupported(got: &str) -> ApiError {
    ApiError::invalid_json(format!(
        "the daemon reads gzip or uncompressed bodies, not {got}"
    ))
    .field("Content-Encoding")
}

fn declared_length(headers: &HeaderMap) -> Option<usize> {
    headers
        .get(header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Why a body stopped.
#[derive(Debug, PartialEq, Eq)]
pub enum BodyError {
    TooLarge,
    /// The gzip stream is broken: its header, its data, its CRC or its length.
    BadGzip(String),
    /// Bytes after the end of the gzip member.
    Trailing,
}

impl BodyError {
    fn into_api(self) -> ApiError {
        match self {
            Self::TooLarge => too_large(),
            Self::BadGzip(why) => ApiError::invalid_json(format!("the gzip body is broken: {why}")),
            Self::Trailing => {
                ApiError::invalid_json("there are bytes after the end of the gzip body")
            }
        }
    }
}

/// The body as it comes in, frame by frame: kept as it is, or inflated, never past `max`.
pub struct Inflate {
    max: usize,
    compressed: usize,
    kind: Kind,
}

enum Kind {
    Plain(Vec<u8>),
    Gzip(Box<GzDecoder<Capped>>),
}

impl Inflate {
    pub fn new(encoding: Encoding, max: usize) -> Self {
        let kind = match encoding {
            Encoding::Plain => Kind::Plain(Vec::new()),
            Encoding::Gzip => Kind::Gzip(Box::new(GzDecoder::new(Capped::new(max)))),
        };
        Self {
            max,
            compressed: 0,
            kind,
        }
    }

    /// The next piece of the body.
    pub fn push(&mut self, mut chunk: &[u8]) -> Result<(), BodyError> {
        match &mut self.kind {
            Kind::Plain(bytes) => {
                if bytes.len().saturating_add(chunk.len()) > self.max {
                    return Err(BodyError::TooLarge);
                }
                bytes.extend_from_slice(chunk);
                Ok(())
            }
            Kind::Gzip(decoder) => {
                self.compressed = self.compressed.saturating_add(chunk.len());
                if self.compressed
                    > self
                        .max
                        .saturating_add(MAX_COMPRESSED - MAX_PUSH_BODY_BYTES)
                {
                    return Err(BodyError::TooLarge);
                }
                while !chunk.is_empty() {
                    let n = decoder.write(chunk).map_err(gzip_error)?;
                    if n == 0 {
                        return Err(BodyError::Trailing);
                    }
                    chunk = chunk.get(n..).unwrap_or_default();
                }
                Ok(())
            }
        }
    }

    /// The body, once the last piece is in: the gzip trailer's CRC-32 and length are checked.
    pub fn finish(self) -> Result<Vec<u8>, BodyError> {
        match self.kind {
            Kind::Plain(bytes) => Ok(bytes),
            Kind::Gzip(decoder) => Ok(decoder.finish().map_err(gzip_error)?.bytes),
        }
    }

    /// How many bytes, after decompression, the body has been offered so far, the refused
    /// last step included: the measure of what a gzip bomb cost.
    pub fn offered(&self) -> usize {
        match &self.kind {
            Kind::Plain(bytes) => bytes.len(),
            Kind::Gzip(decoder) => decoder.get_ref().offered,
        }
    }

    fn refuse(&self, error: BodyError) -> Refusal {
        Refusal {
            error: error.into_api(),
            inflated: self.offered(),
        }
    }
}

fn gzip_error(error: io::Error) -> BodyError {
    if error
        .get_ref()
        .is_some_and(|inner| inner.downcast_ref::<Overflow>().is_some())
    {
        BodyError::TooLarge
    } else {
        BodyError::BadGzip(error.to_string())
    }
}

/// The marker of a [`Capped`] that refused to grow.
#[derive(Debug)]
struct Overflow;

impl std::fmt::Display for Overflow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("over the limit")
    }
}

impl std::error::Error for Overflow {}

/// Where inflated bytes go: refuses to grow past `max`.
struct Capped {
    max: usize,
    bytes: Vec<u8>,
    offered: usize,
}

impl Capped {
    fn new(max: usize) -> Self {
        Self {
            max,
            bytes: Vec::new(),
            offered: 0,
        }
    }
}

impl Write for Capped {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.offered = self.offered.saturating_add(buf.len());
        if self.bytes.len().saturating_add(buf.len()) > self.max {
            return Err(io::Error::other(Overflow));
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;
    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::*;

    const MIB: usize = 1024 * 1024;

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn inflate(body: &[u8], chunk: usize) -> Result<Vec<u8>, BodyError> {
        let mut inflate = Inflate::new(Encoding::Gzip, MAX_PUSH_BODY_BYTES);
        for piece in body.chunks(chunk) {
            inflate.push(piece)?;
        }
        inflate.finish()
    }

    #[test]
    fn a_gzip_body_reads_back_whole_in_any_pieces() {
        let data: Vec<u8> = (0..300_000u32).flat_map(|n| n.to_le_bytes()).collect();
        let body = gzip(&data);
        for chunk in [1, 7, 4096, body.len()] {
            assert_eq!(inflate(&body, chunk).unwrap(), data, "{chunk}");
        }
    }

    #[test]
    fn a_gzip_bomb_costs_the_limit_and_one_step() {
        let bomb = gzip(&vec![b' '; 64 * MIB]);
        assert!(bomb.len() < 100 * 1024, "{}", bomb.len());
        let mut inflate = Inflate::new(Encoding::Gzip, MAX_PUSH_BODY_BYTES);
        let mut refused = None;
        for piece in bomb.chunks(16 * 1024) {
            if let Err(e) = inflate.push(piece) {
                refused = Some(e);
                break;
            }
        }
        assert_eq!(refused, Some(BodyError::TooLarge));
        let offered = inflate.offered();
        assert!(offered > MAX_PUSH_BODY_BYTES, "{offered}");
        assert!(offered <= MAX_PUSH_BODY_BYTES + 64 * 1024, "{offered}");
    }

    #[test]
    fn a_gzip_body_may_come_to_the_limit_and_not_a_byte_more() {
        let max = 100_000;
        for (size, ok) in [(max, true), (max + 1, false)] {
            let body = gzip(&vec![b'a'; size]);
            for chunk in [1, 4096, body.len()] {
                let mut inflate = Inflate::new(Encoding::Gzip, max);
                let read = body
                    .chunks(chunk)
                    .try_for_each(|piece| inflate.push(piece))
                    .and_then(|()| inflate.finish());
                match read {
                    Ok(bytes) => assert!(ok && bytes.len() == size, "{size} {chunk}"),
                    Err(e) => assert!(!ok && e == BodyError::TooLarge, "{size} {chunk}: {e:?}"),
                }
            }
        }
    }

    #[test]
    fn a_plain_body_stops_at_the_limit() {
        let mut inflate = Inflate::new(Encoding::Plain, 10);
        inflate.push(b"0123456789").unwrap();
        assert_eq!(inflate.push(b"x"), Err(BodyError::TooLarge));
    }

    #[test]
    fn a_broken_gzip_is_refused() {
        let good = gzip(b"{\"events\": []}");
        // The CRC-32 is the trailer's first four bytes.
        let mut bad_crc = good.clone();
        let at = bad_crc.len() - 8;
        bad_crc[at] ^= 0xff;
        assert!(matches!(inflate(&bad_crc, 3), Err(BodyError::BadGzip(_))));
        let mut bad_len = good.clone();
        let at = bad_len.len() - 1;
        bad_len[at] ^= 0x01;
        assert!(matches!(inflate(&bad_len, 3), Err(BodyError::BadGzip(_))));
        let cut = good.get(..good.len() - 4).unwrap();
        assert!(matches!(inflate(cut, 3), Err(BodyError::BadGzip(_))));
        assert!(matches!(
            inflate(b"{\"not\": \"gzip\"}", 3),
            Err(BodyError::BadGzip(_))
        ));
        assert!(matches!(inflate(b"", 3), Err(BodyError::BadGzip(_))));
    }

    #[test]
    fn bytes_after_the_gzip_member_are_refused() {
        let mut body = gzip(b"{}");
        body.extend_from_slice(b"\n");
        assert_eq!(inflate(&body, 1), Err(BodyError::Trailing));
        assert_eq!(inflate(&body, body.len()), Err(BodyError::Trailing));
        let mut two = gzip(b"{}");
        two.extend(gzip(b"{}"));
        assert_eq!(inflate(&two, 5), Err(BodyError::Trailing));
    }

    #[test]
    fn a_member_with_fname_and_fextra_is_read() {
        let mut encoder = flate2::GzBuilder::new()
            .filename("events.json")
            .extra(vec![1, 2, 3, 4])
            .comment("from a test")
            .write(Vec::new(), Compression::default());
        encoder.write_all(b"{\"events\": []}").unwrap();
        let body = encoder.finish().unwrap();
        assert_eq!(
            body[3] & 0b0001_1100,
            0b0001_1100,
            "FEXTRA, FNAME and FCOMMENT set"
        );
        assert_eq!(inflate(&body, 2).unwrap(), b"{\"events\": []}");
    }

    #[test]
    fn types_and_encodings() {
        let headers = |pairs: &[(&str, &str)]| {
            let mut map = HeaderMap::new();
            for (name, value) in pairs {
                map.append(
                    header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    HeaderValue::from_str(value).unwrap(),
                );
            }
            map
        };
        for ok in [
            vec![],
            vec![("content-type", "application/json")],
            vec![("content-type", "Application/JSON; charset=utf-8")],
        ] {
            assert!(check_type(&headers(&ok)).is_ok(), "{ok:?}");
        }
        for bad in ["text/plain", "application/x-www-form-urlencoded", ""] {
            assert!(
                check_type(&headers(&[("content-type", bad)])).is_err(),
                "{bad}"
            );
        }
        let cases = [
            (vec![], Ok(Encoding::Plain)),
            (vec![("content-encoding", "identity")], Ok(Encoding::Plain)),
            (vec![("content-encoding", "gzip")], Ok(Encoding::Gzip)),
            (vec![("content-encoding", "GZIP")], Ok(Encoding::Gzip)),
            (vec![("content-encoding", "x-gzip")], Ok(Encoding::Gzip)),
            (vec![("content-encoding", "br")], Err(())),
            (vec![("content-encoding", "deflate")], Err(())),
            (vec![("content-encoding", "gzip, gzip")], Err(())),
            (
                vec![("content-encoding", "gzip"), ("content-encoding", "br")],
                Err(()),
            ),
        ];
        for (pairs, want) in cases {
            assert_eq!(
                encoding(&headers(&pairs)).map_err(|_| ()),
                want,
                "{pairs:?}"
            );
        }
    }
}
