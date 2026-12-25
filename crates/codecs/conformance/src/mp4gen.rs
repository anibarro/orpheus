//! Writes MP4 files for tests: any sample sizes, chunking, `moov` before
//! or after the media, a second track's data between the chunks, edit
//! lists, `iTunSMPB`, tags. Only the boxes the reader looks at (and a few
//! it must step over).

/// What to write.
#[derive(Debug, Clone)]
pub struct Mp4 {
    /// `mp4a` with an `esds` around this AudioSpecificConfig, or `alac`
    /// with this cookie.
    pub alac: bool,
    pub config: Vec<u8>,
    pub samples: Vec<Vec<u8>>,
    /// Samples per chunk, in turn (repeated).
    pub per_chunk: Vec<u32>,
    pub timescale: u32,
    /// Ticks per sample, and of the last one.
    pub delta: u32,
    pub last_delta: u32,
    pub moov_first: bool,
    pub co64: bool,
    /// Bytes of another track between the chunks.
    pub gap: usize,
    /// Zero bytes after every sample inside its size.
    pub pad: usize,
    /// Edit list entries: length (movie ticks of 1 ms), media time.
    pub edits: Vec<(u32, i32)>,
    pub smpb: Option<(u32, u32, u64)>,
    /// `ilst` items: type, data type code, payload.
    pub items: Vec<([u8; 4], u32, Vec<u8>)>,
    /// QuickTime sample description version 1 with a `wave` box.
    pub quicktime: bool,
}

impl Default for Mp4 {
    fn default() -> Self {
        Self {
            alac: false,
            config: vec![0x12, 0x10],
            samples: Vec::new(),
            per_chunk: vec![20],
            timescale: 44_100,
            delta: 1024,
            last_delta: 1024,
            moov_first: true,
            co64: false,
            gap: 0,
            pad: 0,
            edits: Vec::new(),
            smpb: None,
            items: Vec::new(),
            quicktime: false,
        }
    }
}

pub fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    v.extend_from_slice(kind);
    v.extend_from_slice(body);
    v
}

fn be(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_be_bytes()).collect()
}

fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
}

/// A descriptor with a four-byte length, as most encoders write it.
fn desc(tag: u8, body: &[u8]) -> Vec<u8> {
    let n = body.len() as u32;
    let mut v =
        vec![tag, 0x80 | (n >> 21) as u8, 0x80 | (n >> 14) as u8, 0x80 | (n >> 7) as u8, n as u8 & 0x7F];
    v.extend_from_slice(body);
    v
}

impl Mp4 {
    fn chunk_sizes(&self) -> Vec<u32> {
        let mut left = self.samples.len() as u32;
        let mut v = Vec::new();
        let mut i = 0;
        while left > 0 {
            let n = self.per_chunk[i % self.per_chunk.len()].min(left);
            v.push(n);
            left -= n;
            i += 1;
        }
        v
    }

    fn entry(&self) -> Vec<u8> {
        let mut e = vec![0, 0, 0, 0, 0, 0, 0, 1];
        e.extend(be(&[if self.quicktime { 0x0001_0000 } else { 0 }, 0, 0x0002_0010, 0]));
        e.extend(be(&[self.timescale.min(0xFFFF) << 16]));
        let config = if self.alac {
            boxed(b"alac", &cat(&[be(&[0]), self.config.clone()]))
        } else {
            let mut dc = vec![0x40, 0x15, 0, 0, 0];
            dc.extend(be(&[256_000, 128_000]));
            dc.extend(desc(5, &self.config));
            let mut es = vec![0, 1, 0];
            es.extend(desc(4, &dc));
            es.extend(desc(6, &[2]));
            boxed(b"esds", &cat(&[be(&[0]), desc(3, &es)]))
        };
        if self.quicktime {
            e.extend(be(&[1024, 0, 0, 2]));
            let fmt: &[u8; 4] = if self.alac { b"alac" } else { b"mp4a" };
            e.extend(boxed(b"wave", &cat(&[boxed(b"frma", fmt), config, be(&[8, 0])])));
        } else {
            e.extend(config);
        }
        boxed(if self.alac { b"alac" } else { b"mp4a" }, &e)
    }

    fn moov(&self, offsets: &[u64]) -> Vec<u8> {
        let chunks = self.chunk_sizes();
        let n = self.samples.len() as u32;
        let stts = match n {
            0 => be(&[0, 0]),
            _ if self.last_delta == self.delta => be(&[0, 1, n, self.delta]),
            _ => be(&[0, 2, n - 1, self.delta, 1, self.last_delta]),
        };
        let mut runs: Vec<[u32; 3]> = Vec::new();
        for (i, &c) in chunks.iter().enumerate() {
            if runs.last().is_none_or(|r| r[1] != c) {
                runs.push([i as u32 + 1, c, 1]);
            }
        }
        let mut stsc = be(&[0, runs.len() as u32]);
        stsc.extend(be(runs.as_flattened()));
        let mut stsz = be(&[0, 0, n]);
        stsz.extend(self.samples.iter().flat_map(|s| ((s.len() + self.pad) as u32).to_be_bytes()));
        let mut stco = be(&[0, offsets.len() as u32]);
        for &o in offsets {
            if self.co64 { stco.extend(o.to_be_bytes()) } else { stco.extend((o as u32).to_be_bytes()) }
        }
        let stbl = boxed(
            b"stbl",
            &cat(&[
                boxed(b"stsd", &cat(&[be(&[0, 1]), self.entry()])),
                boxed(b"stts", &stts),
                boxed(b"stsc", &stsc),
                boxed(b"stsz", &stsz),
                boxed(if self.co64 { b"co64" } else { b"stco" }, &stco),
            ]),
        );
        let ticks = n.saturating_sub(1) * self.delta + self.last_delta;
        let hdlr = |h: &[u8; 4]| boxed(b"hdlr", &cat(&[be(&[0, 0]), h.to_vec(), be(&[0, 0, 0]), vec![0]]));
        let mdia = boxed(
            b"mdia",
            &cat(&[
                boxed(b"mdhd", &be(&[0, 0, 0, self.timescale, ticks, 0x55C4_0000])),
                hdlr(b"soun"),
                boxed(b"minf", &cat(&[boxed(b"smhd", &be(&[0, 0])), stbl])),
            ]),
        );
        let mut trak = boxed(b"tkhd", &[0; 84]);
        if !self.edits.is_empty() {
            let mut e = be(&[0, self.edits.len() as u32]);
            for &(len, at) in &self.edits {
                e.extend(be(&[len, at as u32, 0x0001_0000]));
            }
            trak.extend(boxed(b"edts", &boxed(b"elst", &e)));
        }
        trak.extend(mdia);
        let mut ilst = Vec::new();
        for (kind, code, data) in &self.items {
            ilst.extend(boxed(kind, &boxed(b"data", &cat(&[be(&[*code, 0]), data.clone()]))));
        }
        if let Some((d, p, v)) = self.smpb {
            let text = format!(" 00000000 {d:08X} {p:08X} {v:016X} 00000000 00000000");
            ilst.extend(boxed(
                b"----",
                &cat(&[
                    boxed(b"mean", &cat(&[be(&[0]), b"com.apple.iTunes".to_vec()])),
                    boxed(b"name", &cat(&[be(&[0]), b"iTunSMPB".to_vec()])),
                    boxed(b"data", &cat(&[be(&[1, 0]), text.into_bytes()])),
                ]),
            ));
        }
        let meta = boxed(b"meta", &cat(&[be(&[0]), hdlr(b"mdir"), boxed(b"ilst", &ilst)]));
        // A video track first: its tables must not be taken.
        let other = boxed(
            b"trak",
            &boxed(
                b"mdia",
                &cat(&[
                    boxed(b"mdhd", &be(&[0, 0, 0, 90_000, 5, 0])),
                    hdlr(b"vide"),
                    boxed(b"minf", &boxed(b"stbl", &boxed(b"stco", &be(&[0, 1, 7])))),
                ]),
            ),
        );
        let mut body = boxed(b"mvhd", &cat(&[be(&[0, 0, 0, 1000, 0]), vec![0; 80]]));
        if self.gap > 0 {
            body.extend(other);
        }
        body.extend(boxed(b"trak", &trak));
        body.extend(boxed(b"udta", &meta));
        boxed(b"moov", &body)
    }

    /// The file.
    #[must_use]
    pub fn write(&self) -> Vec<u8> {
        let mut data = Vec::new();
        let mut offsets = Vec::new();
        let mut it = self.samples.iter();
        for n in self.chunk_sizes() {
            data.extend(std::iter::repeat_n(0xA5u8, self.gap));
            offsets.push(data.len() as u64);
            for s in it.by_ref().take(n as usize) {
                data.extend_from_slice(s);
                data.extend(std::iter::repeat_n(0u8, self.pad));
            }
        }
        let ftyp = boxed(b"ftyp", b"M4A \0\0\0\0M4A mp42");
        let moov_len = if self.moov_first { self.moov(&offsets).len() } else { 0 };
        let base = (ftyp.len() + moov_len + 8) as u64;
        for o in &mut offsets {
            *o += base;
        }
        let mdat = boxed(b"mdat", &data);
        let moov = self.moov(&offsets);
        if self.moov_first { cat(&[ftyp, moov, mdat]) } else { cat(&[ftyp, mdat, moov]) }
    }
}
