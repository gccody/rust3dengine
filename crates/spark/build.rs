//! Sets the `spark_jit` cfg when the native-code JIT tier is compiled in:
//! the `jit` feature is on and the target is one Cranelift generates code
//! for here (x86_64 or aarch64). Everywhere else Spark is interpreter-only.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(spark_jit)");
    println!("cargo::rerun-if-changed=build.rs");
    let feature = std::env::var_os("CARGO_FEATURE_JIT").is_some();
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if feature && (arch == "x86_64" || arch == "aarch64") {
        println!("cargo::rustc-cfg=spark_jit");
    }
}
