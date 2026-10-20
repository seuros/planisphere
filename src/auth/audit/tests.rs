use super::*;
use crate::layers::resolve;
use crate::layers::test_support::candidate;

fn privileges(superuser: bool, bypass_rls: bool, owned: &[&str]) -> Privileges {
    Privileges {
        role: "planisphere".into(),
        superuser,
        bypass_rls,
        owned_unforced: owned.iter().map(|s| (*s).to_owned()).collect(),
    }
}

fn layers(definer: bool, public: bool) -> BTreeMap<String, Layer> {
    let comment = public.then_some(r#"{"public": true}"#);
    let mut c = candidate("tiles", "depots", &["integer"; 3], comment);
    c.security_definer = definer;
    resolve([c]).into_iter().map(|l| (l.id.clone(), l)).collect()
}

#[test]
fn refuses_roles_that_bypass_rls() {
    let none = layers(false, false);
    assert_eq!(
        audit(true, &privileges(true, false, &[]), &none, false).unwrap_err().kind,
        "a superuser"
    );
    assert_eq!(
        audit(true, &privileges(false, true, &[]), &none, false).unwrap_err().kind,
        "BYPASSRLS"
    );
    let accepted =
        audit(true, &privileges(true, false, &[]), &none, true).expect("explicitly allowed");
    assert!(accepted[0].contains("NOT enforced"));
    assert_eq!(
        audit(false, &privileges(true, true, &["t"]), &layers(true, false), false),
        Ok(Vec::new()),
        "auth off: nothing to audit"
    );
}

#[test]
fn warns_about_owned_tables_and_definer_functions() {
    let warnings =
        audit(true, &privileges(false, false, &["public.depots"]), &layers(true, false), false)
            .expect("ok");
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings[0].contains("public.depots") && warnings[1].contains("SECURITY DEFINER"));
    let public =
        audit(true, &privileges(false, false, &[]), &layers(true, true), false).expect("ok");
    assert!(public.is_empty(), "public layers may be definer: {public:?}");
}
