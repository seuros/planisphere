use super::*;

fn row(
    name: &str,
    installed: Option<&str>,
    available: Option<&str>,
) -> (String, Option<String>, Option<String>) {
    (name.to_owned(), installed.map(str::to_owned), available.map(str::to_owned))
}

fn find<'a>(exts: &'a [Extension], name: &str) -> &'a Extension {
    exts.iter().find(|e| e.name == name).unwrap_or_else(|| panic!("{name} listed"))
}

#[test]
fn classifies_installed_available_and_missing() {
    let catalog = Catalog {
        rows: vec![row("postgis", Some("3.6.4"), Some("3.6.4")), row("h3", None, Some("4.2.3"))],
        current_database: "gis".into(),
        cron_database: None,
    };
    let exts = classify(&catalog);
    assert_eq!(exts.len(), KNOWN.len(), "every known extension is reported");
    assert_eq!(find(&exts, "postgis").state(), "installed");
    assert_eq!(find(&exts, "h3").state(), "available");
    assert_eq!(find(&exts, "vector").state(), "missing");
}

#[test]
fn notes_pg_cron_placement_and_pgrouting_major() {
    let catalog = |cron: Option<&str>, routing: &str| Catalog {
        rows: vec![row("pg_cron", None, Some("1.6")), row("pgrouting", None, Some(routing))],
        current_database: "gis".into(),
        cron_database: cron.map(str::to_owned),
    };
    let elsewhere = classify(&catalog(Some("postgres"), "4.0.1"));
    assert!(
        find(&elsewhere, "pg_cron").note.as_deref().is_some_and(|n| n.contains("\"postgres\""))
    );
    assert!(find(&elsewhere, "pgrouting").note.as_deref().is_some_and(|n| n.contains("4.x")));

    let here = classify(&catalog(Some("gis"), "3.8.0"));
    assert_eq!(find(&here, "pg_cron").note, None);
    assert_eq!(find(&here, "pgrouting").note, None, "3.x matches RDS");

    let unloaded = classify(&catalog(None, "3.8.0"));
    assert!(
        find(&unloaded, "pg_cron")
            .note
            .as_deref()
            .is_some_and(|n| n.contains("shared_preload_libraries"))
    );
}

#[test]
fn known_list_has_no_duplicates() {
    let mut names: Vec<&str> = KNOWN.iter().map(|(n, _)| *n).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), KNOWN.len());
}
