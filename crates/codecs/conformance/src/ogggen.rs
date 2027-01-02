//! Writes Ogg streams for tests: any packets, granule positions and packets
//! per page, written from RFC 3533 (the checksum bit by bit).

/// A page: header type flags (1 continued, 2 first, 4 last), its segments.
#[must_use]
pub fn page(serial: u32, seq: u32, flags: u8, granule: u64, lacing: &[u8], body: &[u8]) -> Vec<u8> {
    let mut p = b"OggS\0".to_vec();
    p.push(flags);
    p.extend(granule.to_le_bytes());
    p.extend(serial.to_le_bytes());
    p.extend(seq.to_le_bytes());
    p.extend([0; 4]);
    p.push(lacing.len() as u8);
    p.extend(lacing);
    p.extend(body);
    seal(&mut p);
    p
}

/// Put the right checksum into a page.
pub fn seal(page: &mut [u8]) {
    page[22..26].fill(0);
    let mut crc = 0u32;
    for &b in page.iter() {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = crc << 1 ^ if crc >> 31 != 0 { 0x04C1_1DB7 } else { 0 };
        }
    }
    page[22..26].copy_from_slice(&crc.to_le_bytes());
}

/// Packets, each with the granule position at its end, as a stream: the
/// first on a page of its own, a page ends after the first `headers` ones
/// and after every `per_page` further ones (or when it is full: a packet
/// then goes on).
#[must_use]
pub fn stream(serial: u32, packets: &[(Vec<u8>, u64)], headers: usize, per_page: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let (mut lacing, mut body, mut seq, mut granule) = (Vec::new(), Vec::new(), 0, u64::MAX);
    let mut continued = false;
    for (n, (p, g)) in packets.iter().enumerate() {
        let mut left = &p[..];
        loop {
            let k = left.len().min(255);
            lacing.push(k as u8);
            body.extend(&left[..k]);
            left = &left[k..];
            let ends = k < 255;
            if ends {
                granule = *g;
            }
            let last = n + 1 == packets.len();
            let flush =
                last || n == 0 || n + 1 == headers || n >= headers && (n + 1 - headers) % per_page == 0;
            if lacing.len() == 255 || ends && flush {
                let flags =
                    u8::from(continued) | u8::from(n == 0 && seq == 0) << 1 | u8::from(ends && last) << 2;
                out.extend(page(serial, seq, flags, granule, &lacing, &body));
                continued = !ends;
                lacing.clear();
                body.clear();
                (seq, granule) = (seq + 1, u64::MAX);
            }
            if ends {
                break;
            }
        }
    }
    out
}
