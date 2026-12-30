# Retrom browser maintenance

`main` mirrors upstream. Browser changes are maintained on
`retrom/g88f9cee3c650`, based on upstream commit
`88f9cee3c65061c90e42f3d39bbc4e804644903f`. Work branches use `feat/`, `fix/`
or `build/` and merge into that maintenance branch, never into the mirror.
`retrom-fork.json` defines the ABI and immutable release names. Native upstream
workflows are retained as reference and disabled in the Retrom fork; the
`Retrom browser` workflow tests and releases the supported browser integration.

The host supplies directory metadata and bounded asynchronous reads through
public Content I/O. The core does not download or cache game directories.
JSPI is required. All mutable engine entries are promising roots and serialize
through one bridge queue, including voice decoding triggered by pointer input.
The save overlay exports real native files before checkpoint acknowledgement.
Movie decoders keep bounded queues; selected compressed resources may still be
assembled in memory by native resource decoders.

Native save commands share a header cache indexed by physical file number.
Generic save operations address ordinary, quick and enabled end-save slots;
quick commands translate their relative index using the configured ordinary
slot count. The end-save switch is respected without changing file offsets,
native save bytes or the public checkpoint format. Accepted native exits also
save the last SAVEPOINT to the enabled end slot before reporting exit to the host.
Cancelled exits and title screens without a SAVEPOINT do not create progress.
Asset-free regressions cover these aliases, range checks, metadata edits, file
operations, cache invalidation and exit persistence.

Native global-save import also accepts version 1.3 using the validated common
field layout. Configuration version 1.1 accepts both five and 32 audio categories;
each candidate must consume the complete record before settings are applied.
Absent categories retain their defaults, and invalid or ambiguous layouts fail
without applying partial settings. These readers preserve bundled native saves
without changing the public checkpoint format or selecting behavior by game name.

Browser OVK playback reads and validates the pack index, then reads only the
selected compressed voice or BGM entry through bounded VFS ranges. Native and
browser paths share the index parser; immutable content blocks use the host's
existing bounded cache. File-length queries use metadata without reading file
bytes. The serialized JSPI entry queue and native save contract are unchanged.

Stage aliases BACK/FRONT/NEXT and STAGE[index] share the same command-tail
parser for stage commands, child-list commands and indexed objects. Existing
list operations supply their real results; EXCALL keeps its private stage
owner. Asset-free VM regressions cover native command bytecode, distinct stage
sizes, list resizing, nested objects, legacy chains and private-menu isolation.

The unified browser candidate is built from `game_launcher` so SiglusEngine,
RealLive and AVG32 share one `siglus.mjs` + `siglus_bg.wasm` release under
`adapterAbi: "siglus-host-v1"`. Browser `wasm32-unknown-unknown` builds omit the
compile-time embedded font from `siglus_bg.wasm` and accept a host-provided
shared CJK fallback font (TTF/OTF/TTC) via `options.fontURL` / `options.loadFont`
(`retrom_set_default_font` / `retrom_clear_default_font`), while native/desktop
builds and native tests retain the compile-time embedded OFL Noto Sans SC font.
`game_fs`, `avg32` and `reallive` use bounded JSPI Range reads
(`siglusReadFileRange` / `siglusFileSize`), host-driven virtual clocks for clean
pause/resume, browser-safe stepped MPEG decoding for RealLive movies, in-canvas
dialogs/menus/inputs with zero native browser popups, and native `GAME_SAVE`
persistence.

## Build and test

Use Rust 1.100.0 with target wasm32-unknown-unknown, Node 24.22.1, Python 3.11+
and wasm-bindgen-cli 0.2.130. Linux native tests also need ALSA and udev headers.
`platform/retrom/package-lock.json` fixes esbuild and its transitive inputs.

```sh
rustup target add wasm32-unknown-unknown --toolchain 1.100.0
cargo install wasm-bindgen-cli --version 0.2.130 --locked
python3 -c 'import sys; sys.path.insert(0,"tools"); from build_retrom_candidate import font_inputs; font_inputs()'
RUST_MIN_STACK=16777216 RUSTFLAGS='-A static_mut_refs' cargo test --locked -p siglus_scene_vm --lib -j6
npm ci --prefix platform/retrom
npm test --prefix platform/retrom
python3 tools/build_retrom_candidate.py /absolute/empty/output
```

The font is the pinned OFL Noto Sans SC input. Both its bytes and license are
verified before use; the default path is `dist/retrom-inputs/font/NotoSansSC.ttf`.
No proprietary font or game input is needed for a build or the synthetic tests.
`compatibility-probe` is test-only and is excluded from production Wasm.

## Release and corresponding source

After a reviewed PR passes the browser workflow, squash it into the maintenance
branch. Create an annotated `retrom-core-g88f9cee3c650-rN` tag on that branch.
The tag workflow publishes eight runtime/license files, the complete corresponding
source archive and `rpg-runtime-release.json`. Never move a tag or replace its
assets. Verify all manifest sizes/hashes before pinning the release in runtime.

```sh
python3 tools/build_retrom_release.py /absolute/empty/output retrom-core-g88f9cee3c650-r1 --check
python3 tools/build_retrom_release.py /absolute/output --verify
```

`--check` exercises packaging on a clean PR commit without publishing. Omitting
it additionally requires an annotated tag at HEAD on the maintenance branch.
The source archive contains the exact repository sources, Cargo.lock, all Cargo
registry sources and replacement configuration, patched dependencies, default
font/license, and `.retrom-source.json` identifying the original commit and tree.
It excludes the upstream proprietary font, games, keys, build outputs and Git
history. Its deterministic gzip/tar headers allow packaging to be compared.

To modify and relink LGPL decoder components, extract `siglus-source.tar.gz`,
edit the desired Rust files and run `tools/build_retrom_candidate.py` as above.
Cargo resolves the included sources through `.cargo/config.toml`; use
`CARGO_NET_OFFLINE=true` to enforce offline Cargo resolution. The Node build
tool dependencies can be installed from the included lockfile. The script
recompiles/relinks the complete Wasm, regenerates JSPI glue and bundles JavaScript.
Replace `siglus.mjs` and `siglus_bg.wasm` together in an embedding, or pin a new
immutable fork release in `retrom-runtime/provider-sources.json` and rebuild its
Provider. This supports modification and debugging with a rebuilt decoder;
Retrom imposes no additional restriction on that use.
