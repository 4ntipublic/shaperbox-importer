use anyhow::{anyhow, bail, ensure, Context, Result};
use flate2::{Decompress, FlushDecompress, Status};

pub const CID: &[u8; 32] = b"ABCDEF019182FAEB4361626C43474C33";
pub const MARKER: &[u8] = b"#zip#\0";
const MAX_UNCOMPRESSED: u64 = 64 * 1024 * 1024;

// Determine the exact end of a zlib stream, rejecting truncated/bomb inputs.
pub fn zip_chunk(data: &[u8]) -> Result<&[u8]> {
    let start = data.windows(MARKER.len()).position(|w| w == MARKER)
        .context("no ShaperBox #zip# marker")?;
    let payload = &data[start + MARKER.len()..];
    let mut decoder = Decompress::new(true);
    let mut output = [0u8; 65536];
    loop {
        let before_in = decoder.total_in();
        let before_out = decoder.total_out();
        let status = decoder.decompress(&payload[before_in as usize..], &mut output, FlushDecompress::None)?;
        ensure!(decoder.total_out() <= MAX_UNCOMPRESSED, "state exceeds decompression limit");
        if status == Status::StreamEnd {
            return Ok(&data[start..start + MARKER.len() + decoder.total_in() as usize]);
        }
        ensure!(before_in != decoder.total_in() || before_out != decoder.total_out(), "truncated zlib state");
    }
}

fn u32at(data: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(data.get(at..at.checked_add(4).context("offset overflow")?).context("truncated u32")?.try_into()?))
}
fn u64at(data: &[u8], at: usize) -> Result<usize> {
    let end = at.checked_add(8).context("offset overflow")?;
    let value = u64::from_le_bytes(data.get(at..end).context("truncated u64")?.try_into()?);
    Ok(usize::try_from(value)?)
}

// Parse the standard VST3 chunk directory, not a guessed header field.
pub fn component(data: &[u8]) -> Result<&[u8]> {
    ensure!(data.len() >= 48 && &data[..4] == b"VST3", "invalid VST3 preset header");
    ensure!((&data[8..40]).eq_ignore_ascii_case(CID), "not a ShaperBox 3 class ID");
    let list = u64at(data, 40)?;
    let header_end = list.checked_add(8).context("list overflow")?;
    ensure!(list >= 48 && header_end <= data.len() && &data[list..list+4] == b"List", "invalid VST3 chunk directory");
    let count = u32at(data, list+4)? as usize;
    ensure!(count <= (data.len()-header_end)/20, "truncated chunk table");
    let mut found = None;
    for i in 0..count {
        let at = header_end + i*20;
        if &data[at..at+4] == b"Comp" {
            ensure!(found.is_none(), "duplicate component chunks");
            let offset = u64at(data, at+4)?;
            let size = u64at(data, at+12)?;
            let end = offset.checked_add(size).context("chunk overflow")?;
            ensure!(offset >= 48 && end <= list, "component outside body");
            found = Some(&data[offset..end]);
        }
    }
    let chunk = found.ok_or_else(|| anyhow!("missing component chunk"))?;
    if !chunk.starts_with(MARKER) { bail!("unexpected component format"); }
    zip_chunk(chunk)?;
    Ok(chunk)
}

pub fn wrap(chunk: &[u8]) -> Vec<u8> {
    let comp_offset = 48u64;
    let cont_offset = comp_offset + chunk.len() as u64;
    let list_offset = cont_offset + 8;
    let mut out = Vec::with_capacity(chunk.len()+104);
    out.extend_from_slice(b"VST3");
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(CID);
    out.extend_from_slice(&list_offset.to_le_bytes());
    out.extend_from_slice(chunk);
    out.extend_from_slice(&[0;8]);
    out.extend_from_slice(b"List");
    out.extend_from_slice(&2u32.to_le_bytes());
    for (tag, offset, size) in [(b"Comp",comp_offset,chunk.len() as u64),(b"Cont",cont_offset,8)] {
        out.extend_from_slice(tag);
        out.extend_from_slice(&offset.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::ZlibEncoder, Compression};
    use std::io::Write;
    fn sample() -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(b"fixture state").unwrap();
        [MARKER, &encoder.finish().unwrap()].concat()
    }
    #[test] fn roundtrip() { let chunk = sample(); assert_eq!(component(&wrap(&chunk)).unwrap(), chunk); }
    #[test] fn exact_stream() { let chunk=sample(); let data=[b"junk".as_slice(), &chunk, b"tail"].concat(); assert_eq!(zip_chunk(&data).unwrap(),chunk); }
    #[test] fn rejects_truncated() { let mut chunk=sample(); chunk.pop(); assert!(zip_chunk(&chunk).is_err()); }
    #[test] fn rejects_bad_offset() { let mut data=wrap(&sample()); data[40..48].copy_from_slice(&u64::MAX.to_le_bytes()); assert!(component(&data).is_err()); }
    #[test] fn rejects_wrong_class() { let mut data=wrap(&sample()); data[8]=b'0'; assert!(component(&data).is_err()); }
}
