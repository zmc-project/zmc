//! Бюджети продуктивності панелі (§23.1 специфікації).
//!
//! N-1.2: каталог на 1 000 записів — до 30 мс.
//! N-1.3: каталог на 100 000 записів — до 200 мс до першого кадру.
//! Тут міряється читання й сортування: саме вони визначають ці бюджети.

// Бенчмарк готує файли прямим записом (bigjob place-io OP-1.4).
#![allow(clippy::disallowed_methods)]

use criterion::{Criterion, criterion_group, criterion_main};
use mc_panel::{FileList, SortField};

fn make_dir(count: usize) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..count {
        std::fs::write(dir.path().join(format!("файл-{i:06}.txt")), b"x").unwrap();
    }
    dir
}

fn listing(c: &mut Criterion) {
    for count in [1_000usize, 100_000] {
        let dir = make_dir(count);
        c.bench_function(&format!("читання каталогу на {count}"), |b| {
            b.iter(|| {
                let list = FileList::new(dir.path());
                std::hint::black_box(list.entries().len());
            })
        });
    }
}

fn sorting(c: &mut Criterion) {
    let dir = make_dir(100_000);
    let mut list = FileList::new(dir.path());
    c.bench_function("пересортування 100k за розміром", |b| {
        b.iter(|| {
            list.set_sort_field(SortField::Size);
            std::hint::black_box(list.entries().len());
        })
    });
}

fn matching(c: &mut Criterion) {
    c.bench_function("маска по 100k імен", |b| {
        let names: Vec<String> = (0..100_000).map(|i| format!("файл-{i:06}.txt")).collect();
        b.iter(|| {
            let hits = names
                .iter()
                .filter(|n| mc_panel::glob_match("*-0001*.txt", n))
                .count();
            std::hint::black_box(hits);
        })
    });
}

/// Скільки коштує сам обхід каталогу без нашої моделі: read_dir + lstat.
/// Потрібно, щоб розуміти, що саме впирається в бюджет N-1.3.
fn raw_syscalls(c: &mut Criterion) {
    let dir = make_dir(100_000);
    c.bench_function("лише read_dir на 100k", |b| {
        b.iter(|| {
            let count = std::fs::read_dir(dir.path()).unwrap().flatten().count();
            std::hint::black_box(count);
        })
    });
    c.bench_function("read_dir + lstat на 100k", |b| {
        b.iter(|| {
            let mut total = 0u64;
            for entry in std::fs::read_dir(dir.path()).unwrap().flatten() {
                if let Ok(meta) = entry.path().symlink_metadata() {
                    total += meta.len();
                }
            }
            std::hint::black_box(total);
        })
    });
}

criterion_group!(benches, listing, sorting, matching, raw_syscalls);
criterion_main!(benches);
