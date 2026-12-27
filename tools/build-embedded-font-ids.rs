// The fontdue hasher is a cache identity, not a security check. Compute it
// before linking so first paint need not page in 19 MiB of untouched outlines.
#[allow(dead_code)]
#[path="../vendor/fontdue/src/hash.rs"]
mod fx;
#[allow(dead_code)]
pub fn emit(root:&std::path::Path) {
    use std::{env,fs,path::Path};
    println!("cargo:rerun-if-changed={}", root.join("vendor/fontdue/src/hash.rs").display());
    let native=env::var("CARGO_CFG_TARGET_POINTER_WIDTH").ok().as_deref()==Some(&(usize::BITS).to_string())
        && env::var("CARGO_CFG_TARGET_ENDIAN").ok().as_deref()==Some(if cfg!(target_endian="little") {"little"}else{"big"});
    let mut ids=Vec::new();
    for file in ["SmileySans-Oblique.ttf","SourceHanSansSC-Bold.otf","JetBrainsMono-Bold.ttf"] {
        let path=root.join("assets/fonts/open").join(file);
        println!("cargo:rerun-if-changed={}",path.display());
        ids.push(if native {Some(fx::hash(&fs::read(path).expect("embedded font bytes")))}else{None});
    }
    fs::write(Path::new(&env::var_os("OUT_DIR").unwrap()).join("font-ids.rs"),
        format!("const FONT_IDS: [Option<usize>;3] = {ids:?};")).unwrap();
}
#[allow(dead_code)]
fn main(){emit(std::path::Path::new("."))}
