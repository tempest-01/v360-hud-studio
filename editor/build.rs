#[path="../tools/build-embedded-font-ids.rs"]
mod font_ids;
fn main() { font_ids::emit(std::path::Path::new("..")); tauri_build::build() }
