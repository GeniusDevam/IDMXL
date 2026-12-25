# Dependency and distribution record

Cargo.lock is authoritative for exact selected versions. Rust 1.99.0 is pinned in rust-toolchain.toml. Since 0.2.0, a packaged Python runtime is shipped exclusively with the native libtorrent worker. Users do not need a separate Python installation.

The torrent worker pins libtorrent 2.1.1 and PyInstaller 6.16.0 in `torrent/requirements.txt`. Its staged build-dependencies file records the build environment. Redistribution notices for libtorrent, Boost, Python, OpenSSL and the PyInstaller bootloader exception are in `torrent/notices` and shipped with the worker. The inventory includes hashes of its native components and executable. The worker uses libtorrent's native protocol/disk implementation; Python hosts controls and durable state.

Direct components: anyhow (MIT/Apache-2.0), clap (MIT/Apache-2.0), curl/curl-sys (MIT bindings with curl's own licence), ctrlc (MIT/Apache-2.0), fs2 (MIT/Apache-2.0), rusqlite (MIT) and bundled SQLite (public domain), serde/serde_json (MIT/Apache-2.0), sha2 (MIT/Apache-2.0), url (MIT/Apache-2.0), uuid (MIT/Apache-2.0), windows-sys (MIT/Apache-2.0), and tempfile (MIT/Apache-2.0, test-only).

Native transfer dependencies include libcurl, zlib and nghttp2. Windows Schannel and DPAPI are platform facilities under Microsoft's terms. Unicode/IDNA and other transitive notices must be captured from the actual graph. Cargo metadata and upstream licence files need a complete audit before distribution; this summary is not a licence clearance.

Before public release: generate an SBOM; check every SPDX expression, bundled native source, compiler runtime and installer component; produce notices and matching source/build materials where required; record signing and distribution decisions. Do not ship yt-dlp/FFmpeg/other media helpers until their exact builds and notices have been qualified.

The desktop milestone adds Tauri 2.12.4, tauri-plugin-dialog 2.8.3, React/React DOM 19.3.1, TypeScript, Vite 8.3.4 and their transitives. Its separate Rust graph is locked in apps/desktop/src-tauri/Cargo.lock; npm versions and integrity hashes are locked in apps/desktop/package-lock.json. The save-dialog plugin also introduces a filesystem plugin transitively; the frontend is not granted general filesystem permissions. Prettier 3.6.2 was used as a temporary development formatter and is not a shipped runtime.

Official API references consulted while implementing:

- https://docs.rs/curl/0.4.51/curl/
- https://docs.rs/curl/0.4.51/curl/easy/struct.Easy2.html
- https://docs.rs/curl/0.4.51/curl/multi/struct.Multi.html
- https://www.sqlite.org/pragma.html#pragma_synchronous
- https://tauri.app/start/prerequisites/

The queue/protocol milestone adds httpdate 1.0.3 (MIT/Apache-2.0), tray-icon 0.25.1 via Tauri's tray feature, and static_vcruntime 3.0.0 for the CLI build script. The CLI and desktop use static VCRuntime linkage with Windows' UCRT. This reduces runtime-install prerequisites, but Microsoft compiler/runtime terms still require review. Test-only h2/hpack/hyperframe/cryptography versions are pinned in tests/requirements.txt. PGPy was used only as a development source-signature verifier, with limitations recorded in MEDIA-BUILD.md.

`scripts/sbom.ps1` collects the actual locked Windows Rust graphs, npm lock graph, linked engine native versions, observed NSIS tooling and Windows/WebView2/runtime prerequisites into a CycloneDX 1.6 inventory. It copies 516 root notice files for the current graph and flags 44 missing-root texts; it does not infer licence incompatibility or silently mark them cleared. The current inventory contains 353 components including build/test and optional-platform packages. Embedded native source notices and an artifact-specific runtime inventory still need audit.

The controlled FFmpeg helper experiment has its own exact-source/compiler/configuration record in MEDIA-BUILD.md. It is not bundled in the Core installer. No Python interpreter, extractor runtime or downloaded media helper is shipped by this milestone.

The workflow milestone adds direct use of chrono 0.4.45 (MIT/Apache-2.0, clock/std features) for the computer's local recurrence clock and percent-encoding 2.3.2 (MIT/Apache-2.0) for safe URL-path filename decoding. Both were already represented in the broader desktop dependency inventory. The refreshed inventory still contains 353 components, 516 collected notices and 44 missing-root review entries. Official CycloneDX 1.6 schema validation passed with zero errors; this remains a development inventory rather than licence clearance.

Primary API references: [Chrono Local](https://docs.rs/chrono/0.4.45/chrono/offset/struct.Local.html), [Datelike](https://docs.rs/chrono/0.4.45/chrono/trait.Datelike.html), [percent decoding](https://docs.rs/percent-encoding/2.3.2/percent_encoding/fn.percent_decode_str.html).


## Product layers: 16 October 2026

New direct Rust dependencies are base64 0.22.1, ed25519-dalek 2.2.0, semver 1.0.28 and quick-xml 0.42.0, with exact graphs and licence expressions in the lockfiles/inventory. Controlled FFmpeg/ffprobe 9.0.2 helpers are now bundled under the scoped MEDIA.md workflow, with matching source archive, LGPL-2.1 notice, MinGW runtime terms and build recipe. AAC decoding supplies stream information; output always uses stream copy. No Python, extractor or fixture encoder runtime is shipped.

Release signing uses operator-only cryptography, pinned in scripts/requirements-release.txt; it is separate from the shipped Ed25519 verifier. The refreshed SBOM records hashes for the exact staged FFmpeg executables in addition to locked package graphs. It also writes docs/THIRD-PARTY-NOTICES.txt, which the installer includes. Historic component/notice counts above refer to earlier checkpoints. Root notice collection is not a full redistribution audit; native/static runtime obligations and the product licence remain unresolved before public distribution.
