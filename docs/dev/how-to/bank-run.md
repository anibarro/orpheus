# Run the code banks in an emulator

`cargo xtask bank-run` checks the finished image of `cargo xtask build`
before a player sees it ([02 §3.7](../../plan/02-architecture.md)). It has
two parts:

* **Every long branch** in every code bank against the ELF. Needs nothing;
  alone with `--static`.
* **The image in an emulated Cortex-M4** (`tools/bankrun/bankrun.py`). Needs
  Python with [Unicorn](https://pypi.org/project/unicorn/) 2.1.4.

## Get Unicorn

In a virtual environment outside the repository; nothing is installed in the
system:

```sh
python3 -m venv ~/.local/share/orpheus/unicorn
~/.local/share/orpheus/unicorn/bin/pip install unicorn==2.1.4
export ORPHEUS_UNICORN_PYTHON=~/.local/share/orpheus/unicorn/bin/python
```

Put the last line into your shell's profile. Unicorn is GPL-2.0: a tool of
the workstation, never linked into Orpheus.

## Run it

```sh
cargo xtask build --release
cargo xtask bank-run
cargo xtask bank-run --unbanked DIR   # also the change to an image without banks
```

`DIR` is the `target/orpheus` of a build from before the banks.

Without Unicorn, `bank-run` fails after its first part and says so.
`cargo xtask gate` runs both parts as two steps: `bank-run --static` always,
and `bank-run`, which its summary shows as **not run: no Unicorn** when there
is none. That line is no pass.

## When it fails

* *is in no bank any more*: the run calls one known function in each of four
  banks and compares the result. Name another function of that bank in `REAL`
  (`xtask/src/bank_run.rs`) and in `functions` (`bankrun.py`).
* *the branch at … leads to …*: the linker's output and the slot differ. Do
  not install the image.
