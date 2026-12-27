// SPDX-License-Identifier: Apache-2.0
fn main() {
    println!("cargo:rerun-if-changed=vendor/llhttp");
    println!("cargo:rerun-if-changed=src/http1/parser.c");
    cc::Build::new()
        .include("vendor/llhttp")
        .file("vendor/llhttp/api.c")
        .file("vendor/llhttp/http.c")
        .file("vendor/llhttp/llhttp.c")
        .file("src/http1/parser.c")
        .warnings(false)
        .compile("lexe_llhttp");
}
