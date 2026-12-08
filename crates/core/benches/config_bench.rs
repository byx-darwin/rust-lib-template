//! Benchmarks for creating and composing configuration values.

use std::hint::black_box;

use criterion::{Criterion, criterion_main};

fn benches() {
    use {{ project-name | replace: "-", "_" }}_core::Config;

    let mut criterion = Criterion::default().configure_from_args();
    criterion.bench_function("Config::new", |b| {
        b.iter(|| Config::new(black_box("bench")));
    });
    criterion.bench_function("Config::new + with_description", |b| {
        b.iter(|| {
            Config::new(black_box("bench")).map(|c| c.with_description(black_box("description")))
        });
    });
}

criterion_main!(benches);
