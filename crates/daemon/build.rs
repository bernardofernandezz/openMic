fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if let Err(e) = pkg_config::probe_library("rnnoise") {
        panic!("rnnoise não encontrado: instale o pacote de desenvolvimento do rnnoise\n{e}");
    }
}
