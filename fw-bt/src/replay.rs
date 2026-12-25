use std::io::{self, Read, Write};
use std::process::ExitCode;

use ats2851_prototype::{Error, Serial};

#[cfg(not(feature = "audio-check"))]
use ats2851_prototype::serve;
#[cfg(feature = "audio-check")]
mod audio_check;
#[cfg(feature = "audio-check")]
use audio_check::run as serve;

struct Stdio<'a> {
    input: io::StdinLock<'a>,
    output: io::StdoutLock<'a>,
}

impl Serial for Stdio<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> Result<usize, Error> {
        self.input.read(bytes).map_err(|_| Error::Transport)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<usize, Error> {
        self.output.write(bytes).map_err(|_| Error::Transport)
    }
}

fn main() -> ExitCode {
    let mut port = Stdio { input: io::stdin().lock(), output: io::stdout().lock() };
    if let Err(error) = serve(&mut port) {
        eprintln!("ATS2851 replay failed: {error:?}");
        return ExitCode::FAILURE;
    }
    match port.output.flush() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ATS2851 replay flush failed: {error}");
            ExitCode::FAILURE
        }
    }
}
