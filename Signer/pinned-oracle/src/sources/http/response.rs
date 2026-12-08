//! Bounded response decoding.
use super::*;
pub(super) fn decode(bytes: &[u8], encoding: &str, limit: usize) -> Result<Vec<u8>> {
    use std::io::{Cursor, Read};
    fn bounded(mut r: impl Read, limit: usize) -> Result<Vec<u8>> {
        let mut v = Vec::new();
        r.by_ref().take(limit as u64 + 1).read_to_end(&mut v)?;
        ensure!(v.len() <= limit, "decoded response too large");
        Ok(v)
    }
    match encoding {
        "identity" => {
            ensure!(bytes.len() <= limit, "decoded response too large");
            Ok(bytes.to_vec())
        }
        "gzip" => {
            let mut cursor = Cursor::new(bytes);
            let mut result = vec![];
            let mut members = 0;
            while (cursor.position() as usize) < bytes.len() {
                members += 1;
                ensure!(members <= 64, "compressed response member limit");
                let mut decoder = flate2::bufread::GzDecoder::new(&mut cursor);
                let part = bounded(&mut decoder, limit - result.len())?;
                result.extend(part);
            }
            Ok(result)
        }
        "deflate" => {
            fn inflate(bytes: &[u8], limit: usize, zlib: bool) -> Result<Vec<u8>> {
                use flate2::{Decompress, FlushDecompress, Status};
                let mut decoder = Decompress::new(zlib);
                let mut result = Vec::new();
                loop {
                    let before_in = decoder.total_in();
                    let before_out = decoder.total_out();
                    let mut chunk = [0u8; 8192];
                    let allowed = (limit + 1 - result.len()).min(chunk.len());
                    let status = decoder.decompress(
                        &bytes[before_in as usize..],
                        &mut chunk[..allowed],
                        FlushDecompress::Finish,
                    )?;
                    let produced = (decoder.total_out() - before_out) as usize;
                    result.extend_from_slice(&chunk[..produced]);
                    ensure!(result.len() <= limit, "decoded response too large");
                    if status == Status::StreamEnd {
                        ensure!(
                            decoder.total_in() as usize == bytes.len(),
                            "trailing compressed data"
                        );
                        return Ok(result);
                    }
                    ensure!(
                        decoder.total_in() != before_in || decoder.total_out() != before_out,
                        "truncated compressed response"
                    );
                }
            }
            // Only retry the alternate framing when the zlib header is absent;
            // malformed zlib streams must never be reinterpreted as raw deflate.
            let is_zlib = bytes.len() >= 2
                && bytes[0] & 15 == 8
                && ((bytes[0] as u16) * 256 + bytes[1] as u16).is_multiple_of(31);
            inflate(bytes, limit, is_zlib)
        }
        _ => bail!("unsupported content encoding"),
    }
}
