fn main() {
    let proto = "../proto/im.proto";
    println!("cargo:rerun-if-changed={proto}");
    prost_build::compile_protos(&[proto], &["../proto"]).expect("compile ../proto/im.proto");
}
