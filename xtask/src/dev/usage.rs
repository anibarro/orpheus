//! What each `xtask dev` subcommand takes, checked before anything reaches
//! the player (2026-12-25: `dev slots --help` ran `slots`, which restarted
//! the player into USB recovery).
//!
//! [`check`] sees only the words of the command line: [`super::cmd`] asks it
//! before it takes the device lock, `prof --during` before it opens the
//! port. The table is next to the code that reads the options, not derived
//! from it; the tests hold the two and the help text together.

/// The options and positional arguments of one subcommand.
pub struct Usage {
    pub name: &'static str,
    /// Positional arguments: at least, at most.
    pub words: (usize, usize),
    /// `--name`.
    pub flags: &'static [&'static str],
    /// `--name VALUE` or `--name=VALUE`.
    pub values: &'static [&'static str],
    /// `--name [VALUE]`: a value unless the next word is an option.
    pub maybe: &'static [&'static str],
}

const MANY: usize = usize::MAX;

const fn u(
    name: &'static str,
    words: (usize, usize),
    flags: &'static [&'static str],
    values: &'static [&'static str],
) -> Usage {
    Usage { name, words, flags, values, maybe: &[] }
}

/// Every subcommand of `dispatch`.
pub const USAGES: &[Usage] = &[
    u("state", (0, 0), &[], &[]),
    u("adfu", (0, 0), &[], &[]),
    u("ram", (1, 1), &["debug", "no-wait"], &["test", "wait", "arg", "expect-fault"]),
    u("hil", (1, 1), &[], &[]),
    u("usbtest", (0, 0), &[], &["cycles"]),
    u("usb-cancel", (0, 0), &[], &["rounds"]),
    u("msc-bench", (0, 0), &["check", "same"], &["mib", "file", "runs"]),
    u("log", (0, 0), &[], &[]),
    u("keys", (1, MANY), &[], &[]),
    u("cmd", (1, 1), &[], &["wait"]),
    u("reboot", (0, 0), &[], &[]),
    u("stats", (0, 0), &["irq"], &[]),
    u("put", (2, 2), &["outside-orpheus"], &[]),
    u("demo-card", (0, 0), &["outside-orpheus"], &["dir"]),
    u("suite", (0, MANY), &["list", "update-expected", "sim", "setup", "with-sound", "no-reboot"], &[]),
    u(
        "fuzz-ui",
        (0, 0),
        &["settings", "no-minimise", "play"],
        &["replay", "seed", "minutes", "check-every", "max-replays"],
    ),
    u(
        "soak",
        (0, 1),
        &["list", "sim", "battery", "setup", "with-sound", "no-minimise"],
        &["replay", "hours", "minutes", "seed", "max-replays", "report", "music"],
    ),
    Usage {
        name: "prof",
        words: (0, 0),
        flags: &["burst", "any-build"],
        values: &["window-ms", "top", "update-hot", "lines", "ro-lines", "period-us", "during", "only"],
        maybe: &["pc", "faults"],
    },
    u("usbimage-test", (0, 0), &["rw", "qemu"], &["img", "iso", "banner", "boot-secs"]),
    u("otp-add", (1, 1), &[], &[]),
    u("time", (0, 0), &["set"], &[]),
    u("info", (0, 0), &[], &[]),
    u("stage", (1, 1), &[], &[]),
    u("update", (1, 1), &["no-reboot", "no-pauses"], &["stop-after"]),
    u("update-check", (1, 1), &[], &[]),
    u("slots", (0, 0), &["stay"], &[]),
    u("switch-slot", (0, 0), &[], &[]),
    u("install-boot", (0, 0), &["i-have-a-backup", "check"], &["stage1"]),
    u("stage1-ramtest", (0, 0), &["marked", "hang"], &[]),
    u("boot-restarts", (1, 1), &[], &[]),
    u("install-stage2", (0, 0), &[], &[]),
    u("install-full", (0, 1), &["i-have-a-backup"], &[]),
    u("stage2-ramtest", (0, 0), &["adfu"], &[]),
    u("results", (0, 0), &["stay"], &[]),
    u("mem", (1, 2), &[], &[]),
    u("peek", (1, 2), &["stay"], &[]),
    u("poke", (2, 2), &[], &[]),
    u("dump", (3, 3), &["stay"], &[]),
    u("shot", (1, 1), &[], &[]),
    u("nordump", (3, 3), &["stay"], &[]),
    u("backup-verify", (0, 0), &[], &[]),
    u("save-rockbox", (0, 0), &["stay"], &[]),
    u("restore", (1, 1), &["verify", "i-have-a-backup", "stay"], &[]),
    u("reset", (0, 0), &[], &[]),
];

/// What to do with a command line.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Its arguments are ones the subcommand knows.
    Run,
    /// `--help` or `-h` anywhere: the help, nothing sent.
    Help,
    /// Refused: why. Nothing sent.
    Refuse(String),
}

/// Judge `dev SUB ARGS…` by its words alone.
pub fn check(sub: &str, args: &[String]) -> Verdict {
    if [sub].into_iter().chain(args.iter().map(String::as_str)).any(|a| a == "--help" || a == "-h") {
        return Verdict::Help;
    }
    let Some(us) = USAGES.iter().find(|x| x.name == sub) else {
        return Verdict::Refuse(format!("unknown dev subcommand `{sub}`"));
    };
    let (mut words, mut it) = (0, args.iter().peekable());
    while let Some(a) = it.next() {
        let Some(o) = a.strip_prefix("--") else {
            words += 1;
            if words > us.words.1 {
                return Verdict::Refuse(format!("dev {sub}: `{a}` is one argument too many"));
            }
            continue;
        };
        let (name, given) = o.split_once('=').map_or((o, false), |(n, _)| (n, true));
        if us.maybe.contains(&name) {
            if !given && it.peek().is_some_and(|n| !n.starts_with("--")) {
                it.next();
            }
        } else if us.values.contains(&name) {
            if !given && it.next().is_none() {
                return Verdict::Refuse(format!("dev {sub}: --{name} needs a value"));
            }
        } else if given || !us.flags.contains(&name) {
            return Verdict::Refuse(format!("dev {sub}: unknown option `{a}`"));
        }
    }
    if words < us.words.0 {
        return Verdict::Refuse(format!("dev {sub}: {words} arguments, it needs {}", us.words.0));
    }
    Verdict::Run
}

/// The lines of `help` about `sub`; all of it for a name it does not list.
pub fn help_of(help: &str, sub: &str) -> String {
    let head = |l: &str| l.strip_prefix("  ").filter(|r| !r.starts_with(' ')).map(str::to_string);
    let (mut out, mut on) = (String::new(), false);
    for l in help.lines() {
        if let Some(h) = head(l) {
            on = h.split_whitespace().next() == Some(sub);
        }
        if on {
            out.push_str(l);
            out.push('\n');
        }
    }
    if out.is_empty() { help.to_string() } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISPATCH: &str = include_str!("mod.rs");

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    /// The names `dispatch` matches, from its source.
    fn arms() -> Vec<&'static str> {
        let from = DISPATCH.find("fn dispatch(").unwrap();
        let body = &DISPATCH[from..];
        let body = &body[..body.find("unknown dev subcommand").unwrap()];
        body.lines()
            .filter_map(|l| l.strip_prefix("        \"")?.split_once("\" =>").map(|(n, _)| n))
            .collect()
    }

    /// 2026-12-25: `dev slots --help` restarted the player into USB
    /// recovery. Help and unknown arguments are settled before the lock and
    /// the port, for every subcommand.
    #[test]
    fn regress_dev_help_ran_the_subcommand() {
        for s in arms() {
            for h in ["--help", "-h"] {
                assert_eq!(check(s, &v(&[h])), Verdict::Help, "{s}");
                assert_eq!(check(s, &v(&["a", h, "--x"])), Verdict::Help, "{s}");
            }
            for bad in [&["--no-such-option"][..], &["a", "--no-such-option"], &["--no-such=1"]] {
                assert!(matches!(check(s, &v(bad)), Verdict::Refuse(_)), "{s} {bad:?}");
            }
            let us = USAGES.iter().find(|x| x.name == s).unwrap_or_else(|| panic!("{s} not in USAGES"));
            if us.words.1 != MANY {
                let many = vec!["a".to_string(); us.words.1 + 1];
                assert!(matches!(check(s, &many), Verdict::Refuse(_)), "{s}: too many words");
            }
            if us.words.0 > 0 {
                assert!(matches!(check(s, &[]), Verdict::Refuse(_)), "{s}: too few words");
            }
        }
        assert_eq!(check("--help", &[]), Verdict::Help);
        assert!(matches!(check("slot", &[]), Verdict::Refuse(_)));
        // The order in `cmd`: the verdict, then the lock.
        let cmd = &DISPATCH[DISPATCH.find("pub fn cmd(").unwrap()..DISPATCH.find("fn dispatch(").unwrap()];
        assert!(cmd.find("usage::check").unwrap() < cmd.find("DeviceLock::take").unwrap());
    }

    #[test]
    fn the_table_is_the_dispatchers() {
        let (mut a, mut t) = (arms(), USAGES.iter().map(|x| x.name).collect::<Vec<_>>());
        assert!(a.len() > 30);
        a.sort_unstable();
        t.sort_unstable();
        assert_eq!(a, t);
    }

    /// Every option the help names, and every one the code reads, is known;
    /// a new one that is not would be refused by its own subcommand.
    #[test]
    fn known_options_are_those_of_the_help_and_the_code() {
        let knows = |x: &Usage, o: &str| [x.flags, x.values, x.maybe].iter().any(|l| l.contains(&o));
        for x in USAGES {
            let h = help_of(super::super::HELP, x.name);
            if h == super::super::HELP {
                continue; // not in the help
            }
            // The first lines, up to the description's column.
            for part in h.split("--").skip(1) {
                let o =
                    part.split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')).next();
                let o = o.unwrap().trim_end_matches('-');
                // `soak`'s help names an option of `prof` and back.
                let anywhere = USAGES.iter().any(|y| knows(y, o));
                assert!(o.is_empty() || anywhere, "{}: --{o}", x.name);
            }
        }
        let src = |names: &[&str], text: &str| {
            let code = text.split("#[cfg(test)]\nmod tests").next().unwrap();
            for (call, kind) in [(".flag(\"", 0), (".value(\"", 1), (".flag_or_value(\"", 2)] {
                for part in code.split(call).skip(1) {
                    let o = part.split('"').next().unwrap();
                    let known = USAGES
                        .iter()
                        .filter(|x| names.contains(&x.name))
                        .any(|x| [x.flags, x.values, x.maybe][kind].contains(&o));
                    assert!(known, "{names:?}: --{o} is read but not in USAGES");
                }
            }
        };
        src(&["ram"], include_str!("ram.rs"));
        src(&["usbtest", "usb-cancel"], include_str!("usbtest.rs"));
        src(&["msc-bench"], include_str!("mscbench.rs"));
        src(&["suite"], include_str!("suite.rs"));
        src(&["fuzz-ui"], include_str!("fuzz.rs"));
        src(&["soak"], include_str!("soak.rs"));
        src(&["prof"], include_str!("prof.rs"));
        src(&["usbimage-test"], include_str!("usbimage.rs"));
        src(
            &["update", "install-boot", "install-full", "stage2-ramtest", "restore"],
            include_str!("stage.rs"),
        );
        src(&["update-check"], include_str!("updcheck.rs"));
        src(&["install-boot", "stage1-ramtest"], include_str!("boot.rs"));
        src(&["cmd", "stats", "put", "demo-card", "time", "restore"], DISPATCH);
    }

    #[test]
    fn real_command_lines_pass() {
        for l in [
            "state",
            "ram target/orpheus/bringup-sd.bin --test sd --wait 40 --arg 0xE4A5E001 --arg 46",
            "hil smoke",
            "msc-bench --mib=32 --check",
            "keys ok wait:300 hold:menu",
            "put a.bin /.orpheus/a.bin",
            "demo-card --outside-orpheus",
            "suite nowplaying np_menu --no-reboot",
            "fuzz-ui --seed 1 --minutes 5 --play",
            "soak mixed --minutes 60 --music /Music --music /MIDI",
            "soak --replay x.soak --sim",
            "prof --pc 4 --any-build",
            "prof --faults --only text --burst",
            "update x.ofw --stop-after 4096",
            "restore vendor --verify",
            "mem 0x20000000",
        ] {
            let w: Vec<&str> = l.split(' ').collect();
            assert_eq!(check(w[0], &v(&w[1..])), Verdict::Run, "{l}");
        }
        assert_eq!(check("cmd", &v(&["play /a b.mp3", "--wait", "4"])), Verdict::Run);
        assert_eq!(check("prof", &v(&["--faults", "--during", "soak --replay x"])), Verdict::Run);
        assert_eq!(
            check("cmd", &v(&["status", "--wait"])),
            Verdict::Refuse("dev cmd: --wait needs a value".into())
        );
    }

    #[test]
    fn the_help_of_one_subcommand_is_its_lines() {
        let h = help_of(super::super::HELP, "slots");
        assert!(
            h.starts_with("  slots ") && h.contains("stage 2 started last") && !h.contains("switch-slot")
        );
        assert_eq!(help_of(super::super::HELP, "nothing"), super::super::HELP);
    }
}
