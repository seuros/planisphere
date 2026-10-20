//! Startup audit for the ways row-level security silently stops protecting anything.

use std::collections::BTreeMap;

use crate::db::Privileges;
use crate::layers::Layer;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error(
    "auth is on but role {role:?} is {kind}, so row-level security does not apply to it; \
     connect as an ordinary role (or set auth.allow_privileged_role = true to accept this)"
)]
pub struct PrivilegedRole {
    pub role: String,
    pub kind: &'static str,
}

/// `Err` when auth cannot isolate tenants at all; otherwise warnings worth logging.
pub fn audit(
    auth_enabled: bool,
    privileges: &Privileges,
    layers: &BTreeMap<String, Layer>,
    allow_privileged_role: bool,
) -> Result<Vec<String>, PrivilegedRole> {
    if !auth_enabled {
        return Ok(Vec::new());
    }
    let mut warnings = Vec::new();
    if privileges.bypasses_rls() {
        let kind = if privileges.superuser { "a superuser" } else { "BYPASSRLS" };
        if !allow_privileged_role {
            return Err(PrivilegedRole { role: privileges.role.clone(), kind });
        }
        warnings.push(format!(
            "role {:?} is {kind}: row-level security is NOT enforced",
            privileges.role
        ));
    }
    for table in &privileges.owned_unforced {
        warnings.push(format!(
            "{table} has row-level security but role {:?} owns it without FORCE ROW LEVEL SECURITY, \
             so its policies do not apply to planisphere",
            privileges.role
        ));
    }
    for layer in layers.values().filter(|l| l.security_definer && !l.meta.public) {
        warnings.push(format!(
            "layer {:?} ({}.{}) is SECURITY DEFINER: it runs as its owner, so row-level security \
             sees the owner, not planisphere",
            layer.id, layer.schema, layer.function
        ));
    }
    Ok(warnings)
}

#[cfg(test)]
mod tests;
