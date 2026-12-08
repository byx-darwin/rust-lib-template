//! Generate CLI build-time version information.

fn main() -> std::io::Result<()> {
    built::write_built_file()
}
