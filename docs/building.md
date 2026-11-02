# building, testing, playing

The developer notes behind the [README](../README.md). Design and progress: [design.md](design.md).

## Building

With Nix:

```sh
nix build                # result/lib/clap/mesh vst.clap, result/lib/vst3/mesh vst.vst3
nix build .#windows       # Windows bundles, cross-compiled (mingw-w64, system DLLs only)
nix build .#release       # zips of the Linux and Windows bundles
nix flake check          # unit tests, clippy, clap-validator, end-to-end suite in a headless host
nix run .#e2e -- ~/Music/samples   # the end-to-end suite against a real library (read only)
nix run .#screenshot -- editor.png   # the editor on a virtual X server, playing a demo note
```

Inside the devshell (`nix develop`):

```sh
cargo xtask bundle mesh-vst --release   # target/bundled/mesh vst.clap and .vst3
cargo test -p mesh-vst-core             # generator, sampler and player tests
```

Copy the bundles to `~/.clap` and `~/.vst3` (Linux) or `C:\Program Files\Common Files\CLAP` and
`C:\Program Files\Common Files\VST3` (Windows). The Linux bundles are built by Nix and link against
its libraries; on other distributions they need a glibc at least as new as nixpkgs'.

Releases: in the devshell, `cargo release <version> --execute` sets the workspace version,
commits, tags `v<version>` and pushes. The tag starts the `release` workflow on GitHub
(`.github/workflows/release.yml`), which builds `nix build .#release` and publishes the Linux and
Windows zips (CLAP and VST3) as a GitHub release.

## Windows testing and crash reports

```sh
nix run .#wine-test -- out          # the Windows bundles under Wine (no GPU, no Windows machine needed)
nix run .#symbolize -- report.json  # a crash report's frames as functions and source lines
nix build .#windows-debug           # Windows bundles with their symbols in (for winedbg)
```

`wine-test` runs clap-validator, pluginval (with Steinberg's VST3 validator), pluginval's editor
tests and `hostcheck gui` (the CLAP editor opened and closed in a loop at several scales, two
instances) on software Vulkan, then checks that a test panic, a test access violation and a test
wgpu error each leave a crash report. `out/summary.txt` lists the steps, `out/reports/*.txt` the
resolved reports.

The plugin writes crash reports to `%LOCALAPPDATA%\mesh-vst\reports` (`~/.cache/mesh-vst/reports`):
panics from any thread, native crashes inside its own DLL (Windows), and wgpu validation errors,
which it logs instead of letting wgpu end the host. The editor offers waiting reports on its next
start (send, always send, dismiss), and SET has "report a bug". Sent reports go through the relay in
`report-relay/` and become GitHub issues labelled `report`. The release ships the Windows debug
symbols as `mesh-vst-windows-x86_64-debug-symbols.zip`, for resolving that release's reports.
`MESH_VST_TEST_CRASH=panic|native|wgpu` crashes on purpose when the plugin starts.

Single renders without a DAW:

```sh
nix run .#hostcheck -- render "result/lib/clap/mesh vst.clap" --mode bass --seed 7 --bars 8 --out bass.wav
cargo run -p mesh-vst-core --release --example render -- --mode drums --kick k.wav --snare s.wav --break amen.wav --out drums.wav
```

## Trying it without a DAW, or with a FOSS one

```sh
nix run .#play              # the standalone editor with sound; the VMPK keyboard window plays it
MESH_VST_DEMO=1 nix run .#play   # the same, holding a note from the start
nix run .#qtractor          # Qtractor (own config) opening the testbed: drums + bass following them (Splice), 64 bars looped
```

In Qtractor: Track > Add Track > MIDI, then the track's Plugins tab > Add > "mesh vst", then draw one long note in the clip.

`nix develop` prints every run, test and build command.

## Library

Set the folders in `~/.config/mesh-vst/settings.json`:

```json
{ "library_folders": ["/home/me/Music/Samples"] }
```

(or the `MESH_VST_LIBRARY` environment variable, separated like `PATH`). The first load scans the
folders, later loads read the cache in `~/.cache/mesh-vst/`. Without a library the plugin plays
built-in synthesized sounds.

## Playing it

Put one long note on the track. The note's pitch is the root (bass), its velocity scales the
hits. The pattern follows the song position, so loops and bounces repeat exactly. Set **Mode**
(drums or bass), **Sound seed** and **Pattern seed**, then play with the knobs: Density,
Permute, Variation, Groove, Shape, Morph, Spread and Slide (bass), Tone (drums) and Heat. Each knob's middle is the seed's
own suggestion (Permute: 0 plays the pattern as generated). The mod wheel pushes Permute, pitch
bend bends by **Bend range**. A new instance starts with random seeds and knobs.
