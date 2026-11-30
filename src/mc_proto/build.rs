//! Відбиток схеми для рукостискання (DR-201): хеш FNV-1a тексту
//! `schema/opsbox.capnp` іде в `ZMC_SCHEMA`, з нього й версії пакета
//! складається `mc_proto::BUILD`. Хешується текст разом із коментарями.
//!
//! Версія пакета одна (OP-0.5): перший рядок `debian/changelog` мусить
//! називати ту саму версію, що й крейти, інакше два різні пакети дали б
//! однаковий `BUILD`. Розбіжність — помилка збірки, а не дисципліна.
//! Виняток — відкритий після релізу запис `UNRELEASED` (крок 8 `/release`,
//! запобіжник від релізної збірки на форджі): поки крейти не підняті, версія
//! звіряється із записом під ним, тобто з щойно випущеною.

fn main() {
    println!("cargo:rerun-if-changed=schema/opsbox.capnp");
    println!("cargo:rerun-if-changed=../../debian/changelog");
    let changelog = std::fs::read_to_string("../../debian/changelog").expect("debian/changelog");
    let headers: Vec<&str> = changelog.lines().filter(|line| !line.starts_with(' ') && line.contains('(')).collect();
    let version_of = |header: &str| header.split_once('(').and_then(|(_, rest)| rest.split_once(')')).map_or("", |(version, _)| version).to_string();
    let package = headers.first().map(|header| version_of(header)).unwrap_or_default();
    let crates = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let open = headers.first().is_some_and(|header| header.contains(") UNRELEASED;"));
    let released = headers.get(1).map(|header| version_of(header)).unwrap_or_default();
    assert!(package == crates || (open && released == crates), "debian/changelog names version {package}, the crates are {crates}: raise both together (/changelog X.Y.Z)");
    // Нова версія — новий запис зверху, а не новий номер у заголовку
    // попереднього: повтор версії ламає історію пакета й `dpkg-parsechangelog`
    // (codeReview261011 R-16).
    let mut seen = std::collections::HashSet::new();
    for header in &headers {
        let version = version_of(header);
        assert!(seen.insert(version.clone()), "debian/changelog has two entries {version}: a new version is a new entry on top");
    }
    let schema = std::fs::read("schema/opsbox.capnp").expect("schema/opsbox.capnp");
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in &schema {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    println!("cargo:rustc-env=ZMC_SCHEMA={hash:016x}");
}
