# Contributing

## Setup

### With Nix

With [flakes](https://nixos.wiki/wiki/Flakes) enabled, run `nix develop` in the
repository, or `direnv allow` if you use direnv. This provides every tool below.

### Without Nix

These steps passed `just check` on a clean Ubuntu 24.04 (x86-64) system. Other
distributions need the equivalent packages, and haven't been tested.

1. Install the system packages:

   ```sh
   sudo apt-get install build-essential curl ca-certificates xz-utils pkg-config \
     libasound2-dev libjack-jackd2-dev ffmpeg just
   ```

2. Install stable Rust with [rustup](https://rustup.rs) (tested with 1.100), then
   add the components:

   ```sh
   rustup component add rustfmt clippy
   rustup target add wasm32-unknown-unknown
   ```

3. Install [Node.js](https://nodejs.org) 24. Ubuntu 24.04's own package is older.
4. Install pnpm, using the version in the `packageManager` field of
   [`package.json`](package.json):

   ```sh
   npm install -g pnpm@12.9.0
   ```

   You may need extra permissions for a global install, depending on how you
   installed Node.

This setup is for building and testing. It wasn't used to try playback on a real
device; the Nix shell has extra PipeWire settings for that.

## Checks

Run `just check` before opening a pull request. It covers:

| Task | What it does |
|---|---|
| `just fmt-check` | Rust formatting (`just fmt` fixes it) |
| `just lint` | Clippy on all targets, with warnings as errors |
| `just test` | Rust tests, including the Rust examples in crate READMEs |
| `just wasm` | Builds the browser-safe crates for WebAssembly |
| `just ts` | Installs, type checks and tests the TypeScript packages |

CI also runs `just deny`, which uses [cargo-deny](https://github.com/EmbarkStudios/cargo-deny)
with [`deny.toml`](deny.toml) to check dependency licenses, security advisories,
yanked crates and registry sources. It needs network access. The Nix shell
provides it; otherwise run `cargo install cargo-deny --locked`. Before adding a
dependency, run it; a new license must be added to `deny.toml` with a reason.

The media tests that export files need `ffmpeg` with the `libmp3lame` and
`libvorbis` encoders.

No automated test opens an audio device. If you change how `mm-engine` talks to a
device, try it on real hardware and say what you tested in the pull request.

## Rules the code follows

- **Audio threads don't allocate, free, lock or block.** This applies to
  `Node::process`, `SampleSource::read` and the device callback. When you add
  code on those paths, cover it with an allocation test using
  [`mm-testing`](crates/mm-testing/src/lib.rs); see
  [an existing one](crates/mm-graph/tests/rt_alloc.rs).
- **`mm-core`, `mm-dsp`, `mm-graph` and `mm-playback` must build for
  WebAssembly.** Keep platform-specific dependencies out of them.
- **Treat audio files and RPC input as untrusted.** Decoding stays in Symphonia.
  `ffmpeg` only receives samples the library produced.

## What belongs here

Reusable audio code belongs here. Project formats, editing behavior and user
interfaces belong in the applications that use these libraries. Nothing here may
depend on an application.

The applications that use these libraries aren't public yet; they will be open
source. You can't test your change against them, so maintainers will. This can lead
to review comments about uses you can't see; they'll explain what the library needs
to support.

For a large change or a new crate, open an issue first. A new Rust crate goes in
`crates/` and in the `members` list of the root `Cargo.toml`. A new TypeScript
package goes in `packages/`.

## Sign your commits (DCO)

We use the [Developer Certificate of Origin](https://developercertificate.org)
(DCO) instead of a contributor license agreement. It is a short statement that you
wrote your contribution, or otherwise have the right to submit it under this
project's license. You keep your copyright.

Add a `Signed-off-by` line to every commit by passing `-s`:

```sh
git commit -s -m "Fix the fade-out length"
```

This appends `Signed-off-by: Your Name <you@example.com>`, using the name and email
from your git configuration. Use your real name. If you forgot, amend the last
commit with `git commit --amend -s --no-edit`, or sign several with
`git rebase --signoff origin/main` and then `git push --force-with-lease` to your
own branch.

By signing off you certify the following (Developer Certificate of Origin 1.1):

> (a) The contribution was created in whole or in part by me and I have the right
> to submit it under the open source license indicated in the file; or
>
> (b) The contribution is based upon previous work that, to the best of my
> knowledge, is covered under an appropriate open source license and I have the
> right under that license to submit that work with modifications, whether created
> in whole or in part by me, under the same open source license (unless I am
> permitted to submit under a different license), as indicated in the file; or
>
> (c) The contribution was provided directly to me by some other person who
> certified (a), (b) or (c) and I have not modified it.
>
> (d) I understand and agree that this project and the contribution are public and
> that a record of the contribution (including all personal information I submit
> with it, including my sign-off) is maintained indefinitely and may be
> redistributed consistent with this project or the license(s) involved.

## License of contributions

Contributions are licensed under [MPL-2.0](LICENSE), the same as the project. By
signing off a contribution, you agree to that and confirm that you have the right
to submit it. There is no contributor license agreement; the sign-off is the whole
requirement. Only add dependencies whose licenses are compatible.

The sign-off isn't checked automatically yet. Maintainers check it by hand during
review, and will ask you to add it if it's missing.

Please also follow the [Code of Conduct](CODE_OF_CONDUCT.md). Report security
problems as described in [SECURITY.md](SECURITY.md), not in a public issue.
