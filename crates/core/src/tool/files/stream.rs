use super::mask;
use regex::bytes::Regex;
use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    os::unix::fs::FileExt,
};

const PIECE: u64 = 64 * 1024;
const SNIFF: usize = 8 * 1024;
const PAST_END: &str = "the file ends before that";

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

struct Found {
    bytes: Vec<u8>,
    start: u64,
    lines: Option<(usize, usize)>,
    ended: bool,
}

fn by_line(file: &File, wanted: usize, lines: usize, room: usize) -> Result<Found, String> {
    let mut found: Vec<u8> = Vec::new();
    let (mut start, mut first, mut last, mut taken) = (None, 0, 0, 0);
    let ended = pieces(file, |piece| {
        if piece.line < wanted {
            return true;
        }
        if taken >= lines || found.len() >= room {
            return false;
        }
        if start.is_none() {
            start = Some(piece.at);
            first = piece.line;
        }
        let fits = piece.bytes.len().min(room - found.len());
        found.extend_from_slice(&piece.bytes[..fits]);
        last = piece.line;
        taken += usize::from(piece.ends_line && fits == piece.bytes.len());
        fits == piece.bytes.len()
    })?;
    Ok(Found {
        bytes: found,
        start: start.ok_or(PAST_END)?,
        lines: Some((first, last)),
        ended,
    })
}

fn by_byte(mut file: &File, wanted: u64, lines: usize, room: usize) -> Result<Found, String> {
    let failed = |error: std::io::Error| error.to_string();
    let mut found = Vec::new();
    file.take(SNIFF as u64)
        .read_to_end(&mut found)
        .map_err(failed)?;
    if found.contains(&0) {
        return Err("binary file".to_owned());
    }
    found.clear();
    file.seek(SeekFrom::Start(wanted)).map_err(failed)?;
    file.take(room as u64)
        .read_to_end(&mut found)
        .map_err(failed)?;
    if found.is_empty() {
        return Err(PAST_END.to_owned());
    }
    let mut ended = found.len() < room;
    let last_wanted = found
        .iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'\n')
        .nth(lines.saturating_sub(1));
    if let Some((at, _)) = last_wanted {
        ended &= at + 1 == found.len();
        found.truncate(at + 1);
    }
    Ok(Found {
        bytes: found,
        start: wanted,
        lines: None,
        ended,
    })
}

pub(super) fn window(
    file: &File,
    from: From,
    lines: usize,
    room: usize,
    known: Option<&Regex>,
) -> Result<String, String> {
    let Found {
        bytes: mut found,
        mut start,
        lines: numbers,
        ended,
    } = match from {
        From::Line(wanted) => by_line(file, wanted, lines, room)?,
        From::Byte(wanted) => by_byte(file, wanted, lines, room)?,
    };
    if found.contains(&0) {
        return Err("binary file".to_owned());
    }
    let masked = masked(file, start, &mut found, known)?;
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
    let numbers = numbers.map_or_else(String::new, |(first, last)| {
        format!(", lines {first}-{last}")
    });
    let hidden = if masked {
        format!("{}\n", mask::NOTE)
    } else {
        String::new()
    };
    Ok(format!(
        "{hidden}[bytes {start}-{end}{numbers}; {next}]\n{}",
        String::from_utf8_lossy(&found)
    ))
}

pub(super) fn masked(
    file: &File,
    start: u64,
    found: &mut [u8],
    known: Option<&Regex>,
) -> Result<bool, String> {
    let failed = |error: std::io::Error| error.to_string();
    let lead = start.min(mask::BEFORE as u64) as usize;
    let mut around = vec![0; lead];
    file.read_exact_at(&mut around, start - lead as u64)
        .map_err(failed)?;
    around.extend_from_slice(found);
    let mut after = vec![0; mask::AFTER];
    let read = file
        .read_at(&mut after, start + found.len() as u64)
        .map_err(failed)?;
    around.extend_from_slice(&after[..read]);
    let before = around[lead..lead + found.len()].to_vec();
    mask::mask(&mut around, known);
    found.copy_from_slice(&around[lead..lead + found.len()]);
    Ok(before != found)
}
