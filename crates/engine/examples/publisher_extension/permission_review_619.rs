//! Test Astra's install approval against the pinned uBlock Origin Lite manifest.

use super::{await_result, local_review, sha256, Approved, MAX_MANIFEST_BYTES};
use engine::{extensions, View};
use serde_json::Value;
use std::{
    fs,
    io::{Read, Seek},
    path::Path,
    time::Instant,
};

pub(super) fn check(
    root: &Path,
    view: &View,
    approved: &Approved,
    deadline: Instant,
) -> Result<(), String> {
    // Keep the publisher package intact. These folders contain only manifest
    // data, and the worker's disposable root owns their lifetime.
    let reviewed = root.join("permission-review-619");
    let other = root.join("permission-review-619-other");
    let original_manifest = reviewed.join("manifest.json");
    let mut source = &approved._manifest_pin;
    let mut bytes = Vec::new();
    source.rewind().map_err(|error| error.to_string())?;
    source
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES || sha256(&bytes)? != approved.digest {
        return Err("Could not reproduce the exact approved publisher manifest.".into());
    }
    for folder in [&reviewed, &other] {
        fs::create_dir(folder).map_err(|error| error.to_string())?;
        fs::write(folder.join("manifest.json"), &bytes).map_err(|error| error.to_string())?;
    }
    let accepted = local_review(&reviewed)?;
    reject(view, &other, &accepted, deadline, "different folder")?;

    bytes.push(b'\n');
    fs::write(&original_manifest, bytes).map_err(|error| error.to_string())?;
    reject(
        view,
        &reviewed,
        &accepted,
        deadline,
        "changed manifest bytes",
    )?;

    let mut updated = approved.manifest.clone();
    let permissions = updated["permissions"]
        .as_array_mut()
        .ok_or("The pinned publisher manifest is missing its required permissions list.")?;
    if permissions
        .iter()
        .any(|value| value.as_str() == Some("history"))
    {
        return Err("The pinned package already declares the fixture's history permission.".into());
    }
    permissions.push(Value::String("history".into()));
    write_manifest(&original_manifest, &updated)?;
    reject(
        view,
        &reviewed,
        &accepted,
        deadline,
        "added history permission",
    )?;
    require_scope(&local_review(&reviewed)?, "Permissions", "\"history\"")?;

    // Start from the original again to change only the optional host declaration.
    const OPTIONAL_HOST: &str = "https://scope-review.invalid/*";
    if approved
        .manifest
        .get("optional_host_permissions")
        .and_then(Value::as_array)
        .is_some_and(|hosts| !hosts.is_empty())
    {
        return Err("The pinned package already declares optional host access.".into());
    }
    let mut updated = approved.manifest.clone();
    updated["optional_host_permissions"] = serde_json::json!([OPTIONAL_HOST]);
    write_manifest(&original_manifest, &updated)?;
    reject(
        view,
        &reviewed,
        &accepted,
        deadline,
        "added optional site access",
    )?;
    require_scope(
        &local_review(&reviewed)?,
        "Optional site access",
        &format!("\"{OPTIONAL_HOST}\""),
    )?;

    let items = await_result(deadline, "inventory after rejected approvals", |done| {
        extensions::list(&view.core, done);
    })?;
    if items.iter().any(|item| !item.is_runtime_component()) {
        return Err("The profile contains a user extension after a rejected approval.".into());
    }
    println!("Rejected approval reuse for a different folder, changed manifest bytes, an added history permission and added optional site access. Fresh reviews displayed each addition in its own section. The profile contains no user extensions.");
    Ok(())
}

fn write_manifest(path: &Path, manifest: &Value) -> Result<(), String> {
    let bytes = serde_json::to_vec(manifest).map_err(|error| error.to_string())?;
    fs::write(path, bytes).map_err(|error| error.to_string())
}

fn require_scope(review: &str, heading: &str, value: &str) -> Result<(), String> {
    let heading_line = format!("{heading}\n");
    let scope = review
        .split("\n\n")
        .find_map(|section| section.strip_prefix(heading_line.as_str()));
    if scope.is_some_and(|values| values.split(", ").any(|entry| entry == value)) {
        Ok(())
    } else {
        Err(format!(
            "A fresh review did not show {value} under {heading}."
        ))
    }
}

fn reject(
    view: &View,
    folder: &Path,
    approval: &str,
    deadline: Instant,
    scenario: &str,
) -> Result<(), String> {
    match await_result(deadline, scenario, |done| {
        extensions::add_reviewed(&view.core, folder, approval, done);
    }) {
        Err(error) if error == "The extension has changed. Review its permissions again." => Ok(()),
        Err(error) => Err(format!("Unexpected install result for {scenario}: {error}")),
        Ok(()) => Err(format!("Install accepted stale approval for {scenario}.")),
    }
}
