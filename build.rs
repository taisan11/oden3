fn main() {
    let _ = std::mem::size_of::<deno_core::RuntimeOptions>();
    deno_napi::print_linker_flags("oden3");
}
