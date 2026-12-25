//! Host and QEMU audio fixture. Input is a big-endian sample rate followed
//! by little-endian stereo i16 PCM. Output is big-endian u16 lengths followed
//! by complete media packets. The fixture expects whole SBC frames of PCM.

use ats2851_prototype::a2dp::{SbcConfiguration, SbcSource};
use ats2851_prototype::{Error, Serial, write_all};

const MEDIA_MTU: usize = 400;
const BATCH_SAMPLES: usize = 3 * 256;

pub fn run(port: &mut impl Serial) -> Result<(), Error> {
    let mut rate = [0; 4];
    if read_until_full(port, &mut rate)? != rate.len() {
        return Err(Error::InvalidTransferLength);
    }
    let sample_rate = u32::from_be_bytes(rate);
    let bitpool = match sample_rate {
        44_100 => 53,
        48_000 => 51,
        _ => return Err(Error::InvalidTransferLength),
    };
    let config = SbcConfiguration::select([0x31, 0x15, 2, 53], sample_rate, 2, bitpool, MEDIA_MTU)
        .ok_or(Error::InvalidTransferLength)?;
    let mut source =
        SbcSource::new(config, 0xfffc, 0xffff_fe00, 0x0102_0304).map_err(|_| Error::InvalidTransferLength)?;
    let mut input = [0; BATCH_SAMPLES * 2];
    let mut pcm = [0; BATCH_SAMPLES];
    let mut packet = [0; MEDIA_MTU];
    loop {
        let read = read_until_full(port, &mut input)?;
        if read == 0 {
            return Ok(());
        }
        let samples = read / 2;
        if !read.is_multiple_of(config.parameters().frame_samples() * 2) {
            return Err(Error::InvalidTransferLength);
        }
        for (sample, bytes) in pcm.iter_mut().zip(input[..read].as_chunks::<2>().0) {
            *sample = i16::from_le_bytes(*bytes);
        }
        let progress = source
            .encode(&pcm[..samples], &mut packet)
            .map_err(|_| Error::InvalidTransferLength)?
            .ok_or(Error::InvalidTransferLength)?;
        if progress.consumed != samples {
            return Err(Error::InvalidTransferLength);
        }
        write_all(port, &(progress.bytes as u16).to_be_bytes())?;
        write_all(port, &packet[..progress.bytes])?;
    }
}

fn read_until_full(port: &mut impl Serial, bytes: &mut [u8]) -> Result<usize, Error> {
    let mut filled = 0;
    while filled < bytes.len() {
        let n = port.read(&mut bytes[filled..])?;
        if n == 0 {
            break;
        }
        if n > bytes.len() - filled {
            return Err(Error::InvalidTransferLength);
        }
        filled += n;
    }
    Ok(filled)
}
