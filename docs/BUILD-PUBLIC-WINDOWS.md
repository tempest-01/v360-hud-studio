# Build the clean Windows x64 source

This source tree is a fresh, history-free export with neutral defaults. The separately
authorized production artwork is not part of the MITNC-1.1 source tree. Build requires
Visual Studio Build Tools (Desktop development with C++), the Rust MSVC target, and the
locked Cargo dependencies. The single portable product includes the pinned sensor
bridge and its actual dependencies. Video uses Windows Media Foundation first;
no media dependency is downloaded or bundled. A user-supplied FFmpeg is optional
after native decode fails; see the FFmpeg project's
[Windows build list](https://ffmpeg.org/download.html#build-windows). Do not copy
old private runtimes or settings into this source tree.

For an isolated local preview, use PowerShell from the project's root:

- Run `python tools/generate-neutral-assets.py --check` to verify the neutral artwork
  including the embedded image in the editor's restrictive CSP.
- Compile the product and editor with `build.cmd build --release --locked --target
  x86_64-pc-windows-msvc --features portable,sensor-review`; add `--manifest-path
  editor/Cargo.toml` to compile the editor explicitly. Use `--offline` only with
  a populated Cargo cache. The portable bundler produces only the SensorReview
  product; the legacy Full/Core packages are not reissued by this recipe.
- Before reproducing distributable binaries, use a fresh, dedicated Cargo target.
  Set `CARGO_ENCODED_RUSTFLAGS` to a list separated by character 31 with
  `--remap-path-prefix=actual=virtual` for the target, source root, Cargo home,
  and Rustup home, in that order. The reviewed build uses `/_build`, `/_v360hud`,
  `/_cargo` and `/_rustup`. Supply both Windows and slash-normalized prefixes.
  This retains useful diagnostics but avoids embedding local account/build paths.
  The bridge packaging script already uses compiler `/pathmap`.
- Review the final PE payloads for build-machine paths as ASCII and UTF-16LE
  before publishing. The third-party runtimes should match their pinned
  upstream/reproducible-build digests; do not edit or strip them manually.
- Build in a fresh local review directory with
  `powershell -NoProfile -ExecutionPolicy Bypass -File packaging/build-portable.ps1 -BridgePackageCache <locked-NuGet-cache>`.
  The Windows ZIP is the only runnable product. The separate bridge source
  build archive is input to the matching third-party source/notice companion,
  not another Windows installer.
- Verify the final archives with Python 3.11+:
  `python packaging/audit-external-media.py audit --source <MITNC-ZIP> --product <Windows-ZIP> --companion <third-party-ZIP>`.
  This checks the artifact manifests and ZIP/TAR members recursively, including
  the exact bridge source and product fingerprints. Generate a neutral MITNC-1.1 source
  ZIP from the validated clean source tree via the same script's
  `build-source --root <clean-source-tree> --output <MITNC-ZIP>`.
- Retain matching third-party materials and checksums alongside the product.
  Build, archive and codec checks are not proof of hardware acceptance, codec
  patent clearance, distribution rights, or permission to publish. Review
  candidates retain their local-only markers.

No step above installs drivers, enables startup, raises privileges, or starts
hardware monitoring or pushes a V360 display.

## 0.5.0 companion assembly

Run `packaging/assemble-review-archives.ps1` from the neutral checkout. Pass the
new portable ZIP as `-PackageZip`, the corresponding sensor source ZIP as
`-BridgeSourceZip`, and the unmodified 0.4.0 Third-Party-Sources-and-Notices
ZIP as `-PriorCompanion`. Use a fresh `-OutputDirectory` under target.
The 0.4.0 input is pinned by SHA-256. Its DLL inventory must match the new
runtime before reusing third-party materials. The bridge source and runtime
fingerprints are replaced with the exact 0.5.0 versions.

## Separate 0.5.0 public distribution pipeline

The ordinary scripts above still refuse to publish review kits. The following entry point instead builds a **new** intermediate, checks the complete source/notice set, publishes nothing, and accepts no existing local review product as input. Use a clean committed checkout. A publisher must separately verify upstream rights and the brand authorization. The brand root is private and outside the repository; only the three exact already authorized icons and the derived HTML data URI can overlay the neutral source. See [distribution scope](DISTRIBUTION-0.5.0.md). Never upload scratch.

```powershell
python -B packaging/public-release.py build --scratch <fresh-private-work-directory> --output <fresh-delivery-directory> --prior <official-0.4.0-third-party-zip> --brand-root <approved-private-icon-tree> --nuget <pinned-local-nuget-cache>
python -B packaging/public-release.py verify --commit <final-Git-commit> --directory <delivery-directory>
```

Requires Python 3.11+, the Rust/MSVC tools, offline Cargo dependencies, and the locked bridge build dependencies. Normal public source builds use neutral images. No driver or system-policy change is part of either command.
