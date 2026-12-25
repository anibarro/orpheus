//! The fuzz target's committed corpus and regression inputs, replayed on
//! stable through the body the cargo-fuzz target runs (VER-4); and the seed
//! inputs (`ORPHEUS_WRITE_SEEDS=1 cargo test -p orpheus-playlist --test
//! fuzz_corpus seeds` rewrites `tests/fuzz-corpus/playlist_scan/seed-*`).

#[path = "../fuzz/src/lib.rs"]
mod bodies;
#[path = "../../../tests/replay.rs"]
mod replay;

#[test]
fn playlist_scan_corpus() {
    replay::replay("playlist_scan", bodies::playlist_scan);
}

#[test]
fn seeds() {
    let long = [&b"#EXTINF:1,Long\n"[..], &[b'x'; 1100], b"\n/next.mp3\n"].concat();
    let many: Vec<u8> =
        (0..120).flat_map(|i| format!("#EXTINF:{i},T{i}\n../M/{i}.mp3\n").into_bytes()).collect();
    let v: Vec<(String, Vec<u8>)> = [
        ("m3u", 0u8, &b"#EXTM3U\r\n#EXTINF:215,Ann - One\r\n..\\Music\\one.mp3\r\n#./gone.mp3\r\nD:\\a\\b.mp3\r\nfile:///x/a%20b.mp3\r\nhttp://h/a.mp3\r\n/Music/last.flac"[..]),
        ("m3u-bom", 4, b"\xEF\xBB\xBF#EXTM3U\n#EXTINF:-1,\nCaf\xC3\xA9/\xE2\x80\xA6.mp3\n./x/../y.mp3\n"),
        ("m3u-1251", 8, b"\xCF\xE5\xF1\xED\xFF.mp3\r\n\xCF\\\xE5.mp3\r"),
        ("m3u-long", 0, &long),
        ("m3u-many", 0, &many),
        ("pls", 1, b"[playlist]\nNumberOfEntries=2\nFile1=a\\b.mp3\nTitle1=Bee\nLength1=61\nfile2=c.mp3\nLength2=-1\nVersion=2\n"),
        ("cue", 2, b"PERFORMER \"P\"\nTITLE \"Disc\"\nFILE \"set.flac\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"First\"\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    TITLE \"Second\"\n    INDEX 00 03:58:00\n    INDEX 01 04:00:37\nFILE two.wav WAVE\n  TRACK 03 AUDIO\n    INDEX 01 00:00:74\n"),
    ]
    .into_iter()
    .map(|(n, sel, d)| (n.to_string(), [&[sel], d].concat()))
    .collect();
    for (_, d) in &v {
        bodies::playlist_scan(d);
    }
    replay::write_seeds("playlist_scan", &v);
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config { failure_persistence: None, ..Default::default() })]

    /// Files made of the pieces playlists are made of.
    #[test]
    fn random_lists(sel in 0u8..12, parts in proptest::collection::vec(0usize..24, 0..60)) {
        const P: [&[u8]; 24] = [
            b"\n", b"\r\n", b"#EXTINF:", b"#", b",", b"12", b"-1", b"../", b"..\\", b"/", b"a.mp3", b"File1=",
            b"Title1=", b"File2=", b"FILE \"", b"\" WAVE", b"TRACK 01 AUDIO", b"INDEX 01 ", b"01:02:03", b"\xC3\xA9",
            b"\xE9", b"file://", b"C:", b"%2e%2E%2f",
        ];
        let mut d = vec![sel];
        for p in parts {
            d.extend_from_slice(P[p]);
        }
        bodies::playlist_scan(&d);
    }
}
