//! Decode a contiguous NOR capture from Intel HEX records.

use std::error::Error;
use std::io::{BufRead, Read};

const ADDRESS_LIMIT: u64 = 1 << 24;
const MAX_LINE: u64 = 1 + 2 * (255 + 5) + 2; // Marker, hex bytes, and CRLF.

fn nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

fn parse(line: &[u8], decoded: &mut [u8; 260]) -> Result<usize, &'static str> {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let digits = line.strip_prefix(b":").ok_or("missing record marker")?;
    if !digits.len().is_multiple_of(2) || !(10..=2 * decoded.len()).contains(&digits.len()) {
        return Err("invalid record length");
    }
    let bytes = digits.len() / 2;
    for (slot, digits) in decoded.iter_mut().zip(digits.as_chunks::<2>().0) {
        let high = nibble(digits[0]).ok_or("invalid hex digit")?;
        let low = nibble(digits[1]).ok_or("invalid hex digit")?;
        *slot = (high << 4) | low;
    }
    if usize::from(decoded[0]) + 5 != bytes {
        return Err("record byte count does not match its length");
    }
    if decoded[..bytes].iter().copied().fold(0, u8::wrapping_add) != 0 {
        return Err("record checksum mismatch");
    }
    Ok(bytes)
}

fn partial_record(line: &[u8]) -> bool {
    let Some(digits) = line.strip_prefix(b":") else { return false };
    match digits {
        [high, low, rest @ ..] => match (nibble(*high), nibble(*low)) {
            (Some(high), Some(low)) => {
                let count = usize::from((high << 4) | low);
                rest.len() < 2 * (count + 4) && rest.iter().all(|&digit| nibble(digit).is_some())
            }
            _ => false,
        },
        _ => digits.iter().all(|&digit| nibble(digit).is_some()),
    }
}

pub struct Capture {
    offset: u64,
    end: u64,
    data: Vec<u8>,
    complete: bool,
}

impl Capture {
    pub fn new(offset: u64, bytes: u64) -> Result<Self, Box<dyn Error>> {
        if bytes == 0 || offset >= ADDRESS_LIMIT || bytes > ADDRESS_LIMIT - offset {
            return Err("expected a nonempty span within the NOR's three-byte address space".into());
        }
        Ok(Self { offset, end: offset + bytes, data: Vec::with_capacity(bytes as usize), complete: false })
    }

    pub fn verified_end(&self) -> u64 {
        self.offset + self.data.len() as u64
    }

    pub fn resume_range(&self) -> Option<(u64, u64)> {
        // A lost EOF needs a nonempty replay to provide a fresh EOF.
        let start = self.verified_end().min(self.end - 1);
        (!self.complete).then_some((start, self.end - start))
    }

    pub fn append_log(self, input: impl BufRead) -> Result<Self, Box<dyn Error>> {
        self.read_log(input, true)
    }

    fn read_log(mut self, mut input: impl BufRead, resumable: bool) -> Result<Self, Box<dyn Error>> {
        let mut line = Vec::new();
        let mut decoded = [0; 260];
        let mut base = 0;
        let mut eof = false;
        let mut next = None;
        let mut line_number = 0;
        loop {
            line.clear();
            if (&mut input).take(MAX_LINE).read_until(b'\n', &mut line)? == 0 {
                break;
            }
            line_number += 1;
            if eof {
                return Err(format!("Intel HEX line {line_number}: data after EOF").into());
            }
            if resumable && !line.ends_with(b"\n") && line.len() < MAX_LINE as usize && partial_record(&line)
            {
                break;
            }
            let count = parse(&line, &mut decoded)
                .map_err(|error| format!("Intel HEX line {line_number}: {error}"))?;
            let low = u64::from(u16::from_be_bytes([decoded[1], decoded[2]]));
            let payload = &decoded[4..count - 1];
            match (decoded[3], low, payload) {
                (0, _, [_, ..]) => {
                    let address = base + low;
                    let len = payload.len() as u64;
                    let expected = next.unwrap_or(self.verified_end());
                    let contiguous = if resumable && next.is_none() {
                        (self.offset..=expected).contains(&address)
                    } else {
                        address == expected
                    };
                    if !contiguous || address + len > self.end || low + len > 0x10000 {
                        return Err(format!("Intel HEX line {line_number}: expected contiguous in-range data at {expected:#x}, got {address:#x}").into());
                    }
                    self.merge(address, payload, line_number)?;
                    next = Some(address + len);
                }
                (1, 0, []) => eof = true,
                (4, 0, [high, low]) => base = u64::from(u16::from_be_bytes([*high, *low])) << 16,
                _ => {
                    return Err(
                        format!("Intel HEX line {line_number}: unsupported or malformed record").into()
                    );
                }
            }
        }
        self.complete = eof && next == Some(self.end);
        Ok(self)
    }

    fn merge(&mut self, address: u64, payload: &[u8], line_number: usize) -> Result<(), Box<dyn Error>> {
        let start = (address - self.offset) as usize;
        let overlap = (self.data.len() - start).min(payload.len());
        if let Some(index) = self.data[start..start + overlap]
            .iter()
            .zip(payload)
            .position(|(saved, received)| saved != received)
        {
            let mismatch = address + index as u64;
            return Err(
                format!("Intel HEX line {line_number}: overlapping data differs at {mismatch:#x}").into()
            );
        }
        self.data.extend_from_slice(&payload[overlap..]);
        Ok(())
    }

    pub fn finish(self) -> Result<Vec<u8>, Box<dyn Error>> {
        if !self.complete {
            return Err(format!(
                "Intel HEX capture incomplete: received {} of {} bytes, final log must reach the end with an EOF record",
                self.data.len(),
                self.end - self.offset
            )
            .into());
        }
        Ok(self.data)
    }
}

pub fn decode(input: impl BufRead, offset: u64, bytes: u64) -> Result<Vec<u8>, Box<dyn Error>> {
    Capture::new(offset, bytes)?.read_log(input, false)?.finish()
}

#[cfg(test)]
mod tests {
    use super::{Capture, decode};

    const CROSS_BANK: &str =
        ":020000040000FA\r\n:02FFFE000102FE\n:020000040001F9\n:03000000030405F1\n:00000001FF\n";

    #[test]
    fn decodes_exact_range_across_address_banks() {
        assert_eq!(decode(CROSS_BANK.as_bytes(), 0xfffe, 5).unwrap(), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn rejects_corrupt_or_incomplete_captures() {
        for (capture, offset, bytes) in [
            (CROSS_BANK.replace("030405", "030404"), 0xfffe, 5),
            (CROSS_BANK.replace(":02FFFE000102FE\n", ""), 0xfffe, 5),
            (CROSS_BANK.replace(":02FFFE000102FE\n", ":02FFFE000102FE\n:02FFFE000102FE\n"), 0xfffe, 5),
            (CROSS_BANK.replace(":00000001FF\n", ""), 0xfffe, 5),
            (format!("{CROSS_BANK}:00000001FF\n"), 0xfffe, 5),
            (CROSS_BANK.to_owned(), 0xfffe, 6),
        ] {
            assert!(decode(capture.as_bytes(), offset, bytes).is_err(), "{capture}");
        }
    }

    #[test]
    fn resumes_after_a_torn_record_and_checks_an_overlapping_restart() {
        let first = b":020000040000FA\r\n:02FFFE000102FE\n:0200000400";
        let second = b":01FFFF0002FF\n:020000040001F9\n:03000000030405F1\n:00000001FF\n";
        let capture = Capture::new(0xfffe, 5).unwrap().append_log(&first[..]).unwrap();
        assert_eq!(capture.verified_end(), 0x10000);
        assert_eq!(capture.resume_range(), Some((0x10000, 3)));
        assert_eq!(capture.append_log(&second[..]).unwrap().finish().unwrap(), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn rejects_a_gap_conflicting_overlap_or_corrupt_partial_log() {
        let first = b":02FFFE000102FE\n";
        for (invalid, message) in [
            (
                &b":01FFFF0003FE\n:020000040001F9\n:03000000030405F1\n:00000001FF\n"[..],
                "overlapping data differs at 0xffff",
            ),
            (&b":020000040001F9\n:020001000405F4\n:00000001FF\n"[..], "got 0x10001"),
            (&b":01FFFF0002FE"[..], "checksum mismatch"),
        ] {
            let capture = Capture::new(0xfffe, 5).unwrap().append_log(&first[..]).unwrap();
            let error = capture.append_log(invalid).err().expect("invalid log accepted");
            assert!(error.to_string().contains(message), "{error}");
        }
        assert!(Capture::new(0xfffe, 5).unwrap().append_log(&b":02FFFE0001\n"[..]).is_err());
    }

    #[test]
    fn missing_eof_can_replay_the_final_byte() {
        let capture = Capture::new(0xfffe, 5)
            .unwrap()
            .append_log(CROSS_BANK.strip_suffix(":00000001FF\n").unwrap().as_bytes())
            .unwrap();
        assert_eq!(capture.verified_end(), 0x10003);
        assert_eq!(capture.resume_range(), Some((0x10002, 1)));
        let capture = capture.append_log(&b":020000040001F9\n:0100020005F8\n:00000001FF\n"[..]).unwrap();
        assert_eq!(capture.resume_range(), None);
        assert_eq!(capture.finish().unwrap(), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn final_log_must_reach_the_end_even_when_an_earlier_log_has_every_byte() {
        let full = CROSS_BANK.strip_suffix(":00000001FF\n").unwrap();
        for final_log in [":00000001FF\n", ":02FFFE000102FE\n:00000001FF\n"] {
            let capture = Capture::new(0xfffe, 5).unwrap().append_log(full.as_bytes()).unwrap();
            assert!(capture.append_log(final_log.as_bytes()).unwrap().finish().is_err());
        }
    }
}
