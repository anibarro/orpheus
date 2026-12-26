//! Recording the workstation's input: through PipeWire's own recorder, or
//! nothing (a recording made elsewhere). The tests use a made-up one: no
//! test, and nothing in this tool without the owner's typed yes, opens a
//! sound input.

use std::path::Path;
use std::process::{Child, Command, Stdio};

use anyhow::{Context, Result, ensure};

pub trait Capture {
    /// What is recorded, in words for the owner.
    fn what(&self) -> String;
    /// Record into `to` until [`Capture::stop`].
    fn start(&mut self, to: &Path) -> Result<()>;
    fn stop(&mut self) -> Result<()>;
}

/// `pw-record` on one named input.
pub struct PipeWire {
    input: String,
    rate: u32,
    child: Option<Child>,
}

impl PipeWire {
    pub fn new(input: &str, rate: u32) -> Result<PipeWire> {
        ensure!(
            !input.is_empty() && !input.starts_with('-'),
            "the input needs a name (`pactl list short sources`)"
        );
        ensure!(matches!(rate, 44_100 | 48_000 | 96_000 | 192_000), "--rate 44100, 48000, 96000 or 192000");
        // A monitor records what the workstation plays, not the cable.
        ensure!(!input.ends_with(".monitor"), "{input} is a sound output's monitor, not an input");
        Ok(PipeWire { input: input.into(), rate, child: None })
    }

    fn args(&self, to: &Path) -> Vec<String> {
        let rate = self.rate.to_string();
        [
            "--target",
            &self.input,
            "--rate",
            &rate,
            "--channels",
            "2",
            "--format",
            "s24",
            &to.to_string_lossy(),
        ]
        .map(str::to_string)
        .into()
    }
}

impl Capture for PipeWire {
    fn what(&self) -> String {
        format!("the sound input `{}` of this workstation ({} Hz, stereo)", self.input, self.rate)
    }
    fn start(&mut self, to: &Path) -> Result<()> {
        ensure!(self.child.is_none(), "it records already");
        let mut c = Command::new("pw-record");
        c.args(self.args(to)).stdin(Stdio::null()).stdout(Stdio::null());
        self.child = Some(c.spawn().context("pw-record (PipeWire's recorder)")?);
        Ok(())
    }
    fn stop(&mut self) -> Result<()> {
        let Some(mut c) = self.child.take() else { return Ok(()) };
        if let Some(s) = c.try_wait()? {
            anyhow::bail!("pw-record ended by itself ({s}): is `{}` the input's name?", self.input);
        }
        // SAFETY: a signal to our own child, which has not been waited for;
        // on SIGINT it writes the file's header and ends.
        unsafe { libc::kill(c.id() as i32, libc::SIGINT) };
        c.wait()?;
        Ok(())
    }
}

impl Drop for PipeWire {
    fn drop(&mut self) {
        // However the tool ends, the recording ends with it.
        let _ = self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only the command line: nothing is started.
    #[test]
    fn one_named_input() {
        let p = PipeWire::new("alsa_input.pci-0000_0b_00.3.analog-stereo", 96_000).unwrap();
        let a = p.args(Path::new("/x/capture.wav")).join(" ");
        assert_eq!(
            a,
            "--target alsa_input.pci-0000_0b_00.3.analog-stereo --rate 96000 --channels 2 --format s24 /x/capture.wav"
        );
        assert!(p.what().contains("alsa_input.pci-0000_0b_00.3.analog-stereo"));
        for bad in ["", "--help", "alsa_output.x.monitor"] {
            assert!(PipeWire::new(bad, 96_000).is_err());
        }
    }
}
