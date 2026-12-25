use crate::cpu_probe::count;
use ats2851_prototype::a2dp::{SbcConfiguration, SbcSource};
use core::{arch::asm, hint::black_box, slice};
use orpheus_proto::hash::crc32;

const MAX_MTU: usize = 672;
const MAX_SAMPLES: usize = 2048;
const MAX_PACKETS: u32 = 64;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Configuration {
    sample_rate_hz: u32,
    channels: u32,
    preferred_bitpool: u32,
    media_mtu: u32,
    pcm_samples: u32,
    packets: u32,
    capabilities: [u8; 4],
}

#[repr(C)]
pub struct Report {
    version: u32,
    codec_information: [u8; 4],
    packets: u32,
    pcm_frames_per_packet: u32,
    sbc_frames_per_packet: u32,
    packet_bytes: u32,
    count_cycles_per_tick: u32,
    first_ticks: u32,
    min_ticks: u32,
    max_ticks: u32,
    total_ticks: u64,
    last_packet_crc32: u32,
}

/// Measure repeated calls to the source's SBC encoder and RTP packet builder.
///
/// # Safety
/// Call in privileged MIPS32r2 mode with a running CP0 Count. The config,
/// PCM and report occupy initialized readable or writable storage as
/// appropriate, disjoint from one another and from the image and stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_sbc_bench(
    config: *const Configuration,
    pcm: *const i16,
    out: *mut Report,
) -> i32 {
    if config.is_null()
        || pcm.is_null()
        || out.is_null()
        || !config.is_aligned()
        || !pcm.is_aligned()
        || !out.is_aligned()
    {
        return 1;
    }
    // SAFETY: the caller supplies a live, initialized configuration record.
    let config = unsafe { config.read() };
    let samples = config.pcm_samples as usize;
    let mtu = config.media_mtu as usize;
    let Ok(bitpool) = u8::try_from(config.preferred_bitpool) else { return 1 };
    if !(1..=2).contains(&config.channels)
        || !(2..=250).contains(&bitpool)
        || !(1..=MAX_PACKETS).contains(&config.packets)
        || !(1..=MAX_SAMPLES).contains(&samples)
        || !(1..=MAX_MTU).contains(&mtu)
        || pcm.addr().checked_add(samples * size_of::<i16>()).is_none()
    {
        return 1;
    }
    let Some(selected) = SbcConfiguration::select(
        config.capabilities,
        config.sample_rate_hz,
        config.channels as u8,
        bitpool,
        mtu,
    ) else {
        return 1;
    };
    let frame_samples = selected.parameters().frame_samples();
    if !samples.is_multiple_of(frame_samples) {
        return 1;
    }
    let Ok(mut source) = SbcSource::new(selected, 0xfffc, 0xffff_fe00, 0x0102_0304) else { return 2 };
    // SAFETY: the caller supplies the full block of readable interleaved PCM.
    let pcm = unsafe { slice::from_raw_parts(pcm, samples) };
    let mut packet = [0; MAX_MTU];
    let mut report = Report {
        version: 1,
        codec_information: selected.codec_information(),
        packets: config.packets,
        pcm_frames_per_packet: config.pcm_samples / config.channels,
        sbc_frames_per_packet: (samples / frame_samples) as u32,
        packet_bytes: 0,
        count_cycles_per_tick: count_resolution(),
        first_ticks: 0,
        min_ticks: u32::MAX,
        max_ticks: 0,
        total_ticks: 0,
        last_packet_crc32: 0,
    };
    for index in 0..config.packets {
        let start = count();
        let encoded = source.encode(pcm, &mut packet[..mtu]);
        // Keep each packet's stores observable before the second counter read.
        black_box(&packet);
        let elapsed = count().wrapping_sub(start);
        let Ok(Some(encoded)) = encoded else { return 2 };
        if encoded.consumed != samples {
            return 1;
        }
        if index == 0 {
            report.first_ticks = elapsed;
        }
        report.min_ticks = report.min_ticks.min(elapsed);
        report.max_ticks = report.max_ticks.max(elapsed);
        report.total_ticks += u64::from(elapsed);
        report.packet_bytes = encoded.bytes as u32;
    }
    if report.max_ticks == 0 {
        return 3;
    }
    report.last_packet_crc32 = crc32(&packet[..report.packet_bytes as usize]);
    // SAFETY: the caller owns writable result storage separate from the inputs.
    unsafe { out.write(report) };
    0
}

fn count_resolution() -> u32 {
    let value;
    // SAFETY: the loader calls on MIPS32r2 with hardware register access.
    unsafe {
        asm!(
            ".set push", ".set noat", "rdhwr {value}, $3", ".set pop",
            value = out(reg) value, options(nomem, nostack),
        )
    };
    value
}
