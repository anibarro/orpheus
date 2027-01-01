# Make a release

The website offers one named, tested release: never what a push to `main`
builds. `site/release.toml` names its tag and the SHA-256 of every file; the
Pages workflow downloads that release from GitHub and stops if one file is
another. Without an entry the site is built without release files and the
Install page says so.

1. **Prepare.** In `CHANGELOG.md` turn `[Unreleased]` into
   `[0.1.0] - YYYY-MM-DD`. It must start with a paragraph of at most 256
   bytes: the player shows it before an update. The version stands in the
   manifests of the workspace and of `fw`. On the Install page, bring *State
   on …* and the list under *First install* up to date. No open place
   may be left: `grep -rn "OPEN" CHANGELOG.md site/pages docs/user/install.md`
   finds nothing. Commit.
2. **Build.** On that clean commit:

   ```sh
   rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl   # once
   cargo xtask release
   ```

   writes the files, `manifest.json`, `SHA256SUMS`, `NOTES.md` and
   `release.toml` to `target/orpheus/release/v0.1.0/`. `--draft` does it on
   any commit, to look at. Nothing is published.
3. **Test these very files**: `cargo xtask gate`, `cargo xtask same-bytes`,
   `cargo xtask boot-emu`, the update on the reference player with
   `orpheus-0.1.0.ofw`, and a [test on a volunteer's player](../test-install.md)
   with a start from power-off. The released image must itself write a whole
   update: an update that arrives tests the image that wrote it, not the one
   in it (2026-12-31). So with this release running on the player, `cargo
   xtask dev update-check orpheus-0.1.0.ofw` (into the other slot, without the
   pauses that `dev update` makes), then once more from the Install page.
   **From the release before to this one.** Somebody's first install may break
   off with the files of one release and go on with the next one's. Take the
   files of the last published release, and those just built:

   ```sh
   gh release download v0.1.0 --dir target/orpheus/release/v0.1.0
   ORPHEUS_ALL_CUTS=1 ORPHEUS_FROM=$PWD/target/orpheus/release/v0.1.0 \
     ORPHEUS_TO=$PWD/target/orpheus/release/v0.1.1 \
     cargo test -p orpheus-host --lib two_releases -- --ignored --nocapture
   ```

   The simulated player loses its power at some 1,900 places. At each one the
   new release must go on, Restore must work, and another player's backup
   must be refused. Without `ORPHEUS_ALL_CUTS=1` it is 200 places, in a minute.
4. **Publish** (the owner's decision):

   ```sh
   cd target/orpheus/release/v0.1.0
   git tag v0.1.0 && git push origin v0.1.0
   gh release create v0.1.0 --verify-tag --prerelease --title "Orpheus 0.1.0" \
     --notes-file NOTES.md *.bin orpheus-0.1.0.ofw orpheus-recovery-* orpheus-ramtest-* manifest.json SHA256SUMS
   ```

5. **Offer it on the website**: copy `release.toml` over `site/release.toml`,
   commit, push. This order matters: the release must be public first.

To see the site with the files before step 4:
`cargo xtask site && cargo xtask wasm && cargo xtask install-release --from
target/orpheus/release/v0.1.0` (with the new `site/release.toml`), then open
`target/orpheus/site/install.html` through a local web server.

**A bad release**: revert the commit of step 5, or name the previous release
in `site/release.toml`. Never replace a file of a published release: the
workflow would stop. Make a new version.
