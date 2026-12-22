use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
};

const PIECE: u64 = 64 * 1024;
const SNIFF: usize = 8 * 1024;

pub(super) struct Piece<'a> {
    pub line: usize,
    pub at: u64,
    pub bytes: &'a [u8],
    pub ends_line: bool,
}

pub(super) fn pieces(file: &File, mut each: impl FnMut(Piece<'_>) -> bool) -> Result<bool, String> {
    let mut reader = BufReader::with_capacity(PIECE as usize, file);
    let failed = |error: std::io::Error| error.to_string();
    if reader
        .fill_buf()
        .map_err(failed)?
        .iter()
        .take(SNIFF)
        .any(|byte| *byte == 0)
    {
        return Err("binary file".to_owned());
    }
    let (mut line, mut at) = (1, 0);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        let read = reader
            .by_ref()
            .take(PIECE)
            .read_until(b'\n', &mut buffer)
            .map_err(failed)?;
        if read == 0 {
            return Ok(true);
        }
        let ends_line = buffer.last() == Some(&b'\n');
        let more = each(Piece {
            line,
            at,
            bytes: &buffer,
            ends_line,
        });
        if !more {
            return Ok(false);
        }
        at += read as u64;
        line += usize::from(ends_line);
    }
}

pub(super) fn byte_of(raw: &[u8], shown: usize) -> u64 {
    let (mut bytes, mut seen) = (0, 0);
    for chunk in raw.utf8_chunks() {
        let valid = chunk.valid().len();
        if shown < seen + valid {
            break;
        }
        seen += valid;
        bytes += valid;
        if !chunk.invalid().is_empty() {
            seen += char::REPLACEMENT_CHARACTER.len_utf8();
            bytes += chunk.invalid().len();
        }
    }
    (bytes + shown.saturating_sub(seen)) as u64
}

pub(super) enum From {
    Line(usize),
    Byte(u64),
}

pub(super) fn window(file: &File, from: From, lines: usize, room: usize) -> Result<String, String> {
    let mut found: Vec<u8> = Vec::new();
    let (mut start, mut first, mut last, mut taken) = (None, 0, 0, 0);
    let ended = pieces(file, |piece| {
        let skip = match from {
            From::Line(wanted) if piece.line < wanted => return true,
            From::Line(_) => 0,
            From::Byte(wanted) => {
                let skip = wanted.saturating_sub(piece.at) as usize;
                if skip >= piece.bytes.len() {
                    return true;
                }
                skip
            }
        };
        if taken >= lines || found.len() >= room {
            return false;
        }
        if start.is_none() {
            start = Some(piece.at + skip as u64);
            first = piece.line;
        }
        let rest = &piece.bytes[skip..];
        let fits = rest.len().min(room - found.len());
        found.extend_from_slice(&rest[..fits]);
        last = piece.line;
        taken += usize::from(piece.ends_line && fits == rest.len());
        fits == rest.len()
    })?;
    let Some(mut start) = start else {
        return Err("the file ends before that".to_owned());
    };
    if found.contains(&0) {
        return Err("binary file".to_owned());
    }
    let lead = found
        .iter()
        .take(3)
        .take_while(|byte| **byte & 0b1100_0000 == 0b1000_0000)
        .count();
    found.drain(..lead);
    start += lead as u64;
    if let Err(error) = std::str::from_utf8(&found)
        && error.error_len().is_none()
    {
        found.truncate(error.valid_up_to());
    }
    let end = start + found.len() as u64;
    let next = match file.metadata() {
        Ok(metadata) if ended && end >= metadata.len() => "end of file".to_owned(),
        _ => format!("the file continues: read_file with byte {end}"),
    };
    Ok(format!(
        "[bytes {start}-{end}, lines {first}-{last}; {next}]\n{}",
        String::from_utf8_lossy(&found)
    ))
}
