//! Rebuild the server when application migrations are added.

fn main() {
    println!("cargo::rerun-if-changed=../../database/migrations");
    println!("cargo::rerun-if-changed=database/queue-migrations");
}
