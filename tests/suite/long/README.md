# The `long_blocks` journey's sound

`dense.flac`: eight blocks of 4,608 frames, 48 kHz, 24 bits, 2 Mbit/s: pink
noise that swells, over two moving tones; made here, no recording. The set-up
repeats its frames to 132 s (`flac_repeated` in `xtask/src/dev/suite.rs`).
Dense on purpose: `join.flac` codes to 250 kbit/s, a fourth or less of real
music, and is read from the card as much more seldom.

    ffmpeg -filter_complex "anoisesrc=c=pink:r=48000:a=0.35:d=270:s=7,tremolo=f=2.1:d=0.75[n1];\
    anoisesrc=c=pink:r=48000:a=0.35:d=270:s=8,tremolo=f=1.7:d=0.6[n2];<two tones, 0.16>[m];\
    [n1][n2]join=inputs=2:channel_layout=stereo[n];[n][m]amix=inputs=2:normalize=0,alimiter=limit=0.8[o]" …
    ffmpeg -ss 20 -i … -frames:a 8 -sample_fmt s32 -bits_per_raw_sample 24 -frame_size 4608 dense.flac
