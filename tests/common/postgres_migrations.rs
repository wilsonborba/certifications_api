//! Fixtures provision the same numbered SQL directory as deployment, without a
//! separate historical list that can omit new columns consumed by current code.
use std::{collections::BTreeSet, path::Path};

pub fn all() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let paths: BTreeSet<_> = std::fs::read_dir(&root)
        .expect("production migration directory must exist")
        .map(|entry| entry.expect("read migration entry").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "sql"))
        .collect();
    assert!(
        !paths.is_empty(),
        "fixture cannot provision an empty schema"
    );
    paths
        .into_iter()
        .map(|path| {
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            assert!(
                name.as_bytes()
                    .get(..3)
                    .is_some_and(|prefix| prefix.iter().all(u8::is_ascii_digit)),
                "migration must have its deployment sequence: {name}"
            );
            let sql = std::fs::read_to_string(&path).expect("read production migration SQL");
            (name, sql)
        })
        .collect()
}
