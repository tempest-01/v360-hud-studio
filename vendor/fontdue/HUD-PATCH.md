# Fontdue 0.9.5 local patch

Official registry release [fontdue 0.9.5](https://crates.io/crates/fontdue/0.9.5), upstream revision
[1a84e6d31ad8f91be74a2d446a8e966e2bf4ba88](https://github.com/mooman219/fontdue/commit/1a84e6d31ad8f91be74a2d446a8e966e2bf4ba88).
Registry archive SHA-256: e796cb6894e6418daacea84b28dd4f98d3b32c74d5bb452ba1ecfbf5ad8e84ca.

Only upstream Rust sources, manifest, README, and full license/attribution texts are retained.
Upstream offers MIT OR Apache-2.0 OR Zlib. This copy preserves those notices and the files under licenses/.

The local diff is limited to src/font.rs (+ a lazy glyph store). Source font coverage, character mapping,
settings, curves, metrics, glyph flattening, antialiasing, and external/embedded fallback choices are unchanged.
The original eager API remains available for equivalence tests. This is a local preview change, not public release approval.

0.5.0: added from_embedded_bytes_lazy for immutable embedded fonts. It reuses the identity computed for those exact bytes at build time; normal and external fonts continue to compute their identity normally. Original upstream licenses apply.
