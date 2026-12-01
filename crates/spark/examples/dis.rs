//! Prints the bytecode of a Spark file (`cargo run -p spark-lang --example
//! dis -- path/to/script.spk`), or its diagnostics if it does not compile.
//! Useful when working on the compiler.

#![allow(clippy::print_stdout)]

fn main() {
    let Some(path) = std::env::args().nth(1) else {
        println!("usage: dis <script.spk>");
        return;
    };
    let src = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => {
            println!("cannot read {path}: {e}");
            return;
        }
    };
    let reg: spark::HostRegistry<()> = spark::HostRegistry::new();
    match spark::compile(&src, &path, &reg) {
        Ok(m) => println!("{}", m.disassemble()),
        Err(d) => println!("{}", spark::render_all(&d, &src, &path)),
    }
}
