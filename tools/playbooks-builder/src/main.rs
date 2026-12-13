use feno_protocol::{
    TriggerSpec,
    playbooks::{BlueprintVarType, ParsedBlueprintTemplate, instantiate_blueprint, parse_blueprint_template},
};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    env, fs,
    path::Path,
};

type Result<T> = std::result::Result<T, String>;

const EXPECTED_OFFICIAL_PLAYBOOKS: [&str; 12] = [
    "ci-branch-autofix",
    "container-crashloop-doctor",
    "homelab-hygiene-watchman",
    "issue-label-triage",
    "main-perf-guard",
    "nightly-flake-sweep",
    "pr-security-review",
    "renovate-breakage-healer",
    "sentry-regression-watch",
    "stale-blocker-digest",
    "systemd-failure-responder",
    "weekly-release-draft",
];

#[derive(Debug, Deserialize)]
struct CommunityPlaybooksFile {
    #[serde(default)]
    playbooks: Vec<CommunityPlaybookEntry>,
}

#[derive(Debug, Deserialize)]
struct CommunityPlaybookEntry {
    slug: String,
    repo: String,
    commit: String,
    #[serde(default)]
    subdir: String,
}

fn validate_community_playbooks(root: &Path) -> Result<()> {
    let path = root.join("external/community-playbooks.toml");
    let raw = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let parsed: CommunityPlaybooksFile =
        toml::from_str(&raw).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut seen = HashSet::new();
    for entry in parsed.playbooks {
        if !seen.insert(entry.slug.clone()) {
            return Err(format!("duplicate community playbook slug '{}'", entry.slug));
        }
        if !entry.repo.starts_with("https://") {
            return Err(format!(
                "community playbook '{}' repo must use https://",
                entry.slug
            ));
        }
        if entry.commit.len() != 40
            || !entry
                .commit
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(format!(
                "community playbook '{}' commit '{}' must be a 40-char lowercase hex SHA",
                entry.slug, entry.commit
            ));
        }
        if entry.subdir.starts_with('/') || entry.subdir.contains("..") {
            return Err(format!(
                "community playbook '{}' has unsafe subdir '{}'",
                entry.slug, entry.subdir
            ));
        }
    }
    Ok(())
}

fn build_deterministic_tar_zst(slug: &str, tmpl_bytes: &[u8]) -> Result<Vec<u8>> {
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(tmpl_bytes.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(0);
    header.set_uid(0);
    header.set_gid(0);
    header.set_username("").map_err(|e| e.to_string())?;
    header.set_groupname("").map_err(|e| e.to_string())?;
    header.set_cksum();
    tar.append_data(&mut header, format!("{slug}/playbook.md.tmpl"), tmpl_bytes)
        .map_err(|e| e.to_string())?;
    let raw_tar = tar.into_inner().map_err(|e| e.to_string())?;
    zstd::encode_all(raw_tar.as_slice(), 3).map_err(|e| format!("zstd encode failed: {e}"))
}

fn runtime_mustache_tokens(raw: &str) -> BTreeSet<String> {
    let re = Regex::new(r"\{\{[^{}]+\}\}").unwrap();
    re.find_iter(raw).map(|m| m.as_str().to_string()).collect()
}

fn generate_var_matrix(parsed: &ParsedBlueprintTemplate) -> Result<Vec<BTreeMap<String, String>>> {
    let mut axes: Vec<(String, Vec<String>)> = Vec::new();
    for (name, spec) in &parsed.header.vars {
        let choices = match spec.var_type {
            BlueprintVarType::Enum => spec.values.clone(),
            BlueprintVarType::Boolean => vec!["false".into(), "true".into()],
            BlueprintVarType::Channel if !spec.required => {
                let mut v = vec![String::new()];
                if let Some(ex) = spec.example.as_ref().filter(|s| !s.is_empty()) {
                    v.push(ex.clone());
                }
                v
            }
            _ => {
                let val = spec
                    .default
                    .clone()
                    .or_else(|| spec.example.clone())
                    .ok_or_else(|| {
                        format!(
                            "blueprint '{}' var '{name}' must define default or example for CI matrix",
                            parsed.header.slug
                        )
                    })?;
                vec![val]
            }
        };
        axes.push((name.clone(), choices));
    }

    let mut combos = vec![BTreeMap::new()];
    for (name, choices) in axes {
        let mut next = Vec::with_capacity(combos.len() * choices.len());
        for existing in &combos {
            for choice in &choices {
                let mut map = existing.clone();
                map.insert(name.clone(), choice.clone());
                next.push(map);
            }
        }
        combos = next;
    }
    Ok(combos)
}

fn summarize_trigger(trigger: &TriggerSpec) -> String {
    match trigger {
        TriggerSpec::Cron { expr, .. } => format!("cron:{expr}"),
        TriggerSpec::Interval { every_ms, .. } => format!("interval:{}m", every_ms / 60_000),
        TriggerSpec::At { timestamp_ms, .. } => format!("at:{timestamp_ms}"),
        TriggerSpec::BuiltInEvent { source } => format!("event:{source}"),
        TriggerSpec::McpEvent { plugin, event } => format!("mcp:{plugin}/{event}"),
    }
}

pub fn audit_and_pack(root: &Path, write_dist: bool) -> Result<(Value, BTreeMap<String, Vec<u8>>)> {
    validate_community_playbooks(root)?;

    let schema_path = root.join("schema/blueprint.schema.json");
    let schema_val: Value = serde_json::from_str(
        &fs::read_to_string(&schema_path)
            .map_err(|e| format!("{}: {e}", schema_path.display()))?,
    )
    .map_err(|e| format!("invalid blueprint schema JSON: {e}"))?;
    let compiled = jsonschema::JSONSchema::compile(&schema_val).map_err(|e| e.to_string())?;

    let official_dir = root.join("playbooks/official");
    let mut dirs = Vec::new();
    for entry in fs::read_dir(&official_dir)
        .map_err(|e| format!("{}: {e}", official_dir.display()))?
    {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.path().is_dir() {
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| "non-UTF-8 playbook directory".to_string())?;
            dirs.push((name, entry.path()));
        }
    }
    dirs.sort_by(|a, b| a.0.cmp(&b.0));

    let found: HashSet<&str> = dirs.iter().map(|(n, _)| n.as_str()).collect();
    for expected in EXPECTED_OFFICIAL_PLAYBOOKS {
        if !found.contains(expected) {
            return Err(format!("missing required official playbook '{expected}'"));
        }
    }

    let phase1_re = Regex::new(r"\[\[\s*([a-zA-Z0-9_.-]+)\s*\]\]").unwrap();
    let mut playbooks_json = Vec::new();
    let mut archives = BTreeMap::new();

    for (dir_name, dir_path) in dirs {
        let tmpl_path = dir_path.join("playbook.md.tmpl");
        let raw = fs::read_to_string(&tmpl_path)
            .map_err(|e| format!("{}: {e}", tmpl_path.display()))?;
        if raw.contains("TODO") || raw.contains("FIXME") {
            return Err(format!("{}: contains TODO/FIXME placeholder", tmpl_path.display()));
        }
        let parsed = parse_blueprint_template(&raw)
            .map_err(|e| format!("{}: {e:#}", tmpl_path.display()))?;
        if parsed.header.slug != dir_name {
            return Err(format!(
                "{}: blueprint slug '{}' != directory '{dir_name}'",
                tmpl_path.display(),
                parsed.header.slug
            ));
        }

        let header_json = serde_json::to_value(&parsed.header).map_err(|e| e.to_string())?;
        if let Err(errors) = compiled.validate(&header_json) {
            let msg = errors.map(|e| e.to_string()).collect::<Vec<_>>().join("; ");
            return Err(format!("{}: schema validation failed: {msg}", tmpl_path.display()));
        }

        let expected_runtime_tokens = runtime_mustache_tokens(&raw);
        let matrix = generate_var_matrix(&parsed)?;
        assert!(!matrix.is_empty());

        let mut canonical_spec = None;
        let mut all_required_plugins = BTreeSet::new();

        for (idx, vars) in matrix.iter().enumerate() {
            let inst = instantiate_blueprint(
                &parsed,
                &parsed.header.slug,
                "core-maintainer",
                idx % 2 == 0,
                vars,
            )
            .map_err(|e| format!("{}: matrix combo #{idx} ({vars:?}) failed: {e:#}", tmpl_path.display()))?;

            // Assert zero leftover Phase-1 `[[ ... ]]` tokens (excluding TOML `[[triggers]]`).
            for m in phase1_re.find_iter(&inst.markdown) {
                if m.as_str() != "[[triggers]]" {
                    return Err(format!(
                        "{}: leftover Phase-1 placeholder '{}' after rendering",
                        tmpl_path.display(),
                        m.as_str()
                    ));
                }
            }

            // Assert 100% of runtime `{{ ... }}` placeholders survived verbatim!
            let actual_runtime_tokens = runtime_mustache_tokens(&inst.markdown);
            for tok in &expected_runtime_tokens {
                if !actual_runtime_tokens.contains(tok) {
                    return Err(format!(
                        "{}: runtime placeholder '{tok}' was lost during Phase-1 rendering",
                        tmpl_path.display()
                    ));
                }
            }

            for p in &inst.resolved_required_plugins {
                all_required_plugins.insert(p.clone());
            }
            if canonical_spec.is_none() {
                canonical_spec = Some(inst.spec);
            }
        }

        let spec = canonical_spec.unwrap();
        let archive_bytes = build_deterministic_tar_zst(&parsed.header.slug, raw.as_bytes())?;
        let sha256 = hex::encode(Sha256::digest(&archive_bytes));
        let archive_name = format!("{}-{}.tar.zst", parsed.header.slug, parsed.header.version);
        archives.insert(archive_name.clone(), archive_bytes);

        let triggers_summary: Vec<String> = spec.triggers.iter().map(summarize_trigger).collect();

        playbooks_json.push(json!({
            "slug": parsed.header.slug,
            "name": parsed.header.name,
            "tier": "official",
            "version": parsed.header.version,
            "category": parsed.header.category,
            "description": parsed.header.description,
            "mode": spec.mode,
            "triggers_summary": triggers_summary,
            "concurrency": spec.execution.concurrency,
            "debounce_ms": spec.execution.debounce_ms,
            "required_plugins": all_required_plugins.into_iter().collect::<Vec<_>>(),
            "recommended_skills": parsed.header.recommended_skills,
            "vars": parsed.header.vars,
            "archive_url": format!("https://fenocroft.dev/playbooks/v1/packages/{archive_name}"),
            "sha256": sha256,
        }));
    }

    let generated_at = env::var("PLAYBOOKS_GENERATED_AT").unwrap_or_else(|_| {
        fs::read_to_string(root.join("dist/index.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v["generated_at"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "2026-12-12T00:00:00Z".to_owned())
    });

    let index = json!({
        "schema_version": 1,
        "generated_at": generated_at,
        "playbooks": playbooks_json,
    });

    if write_dist {
        let pkg_dir = root.join("dist/packages");
        fs::create_dir_all(&pkg_dir).map_err(|e| e.to_string())?;
        for (name, bytes) in &archives {
            fs::write(pkg_dir.join(name), bytes).map_err(|e| e.to_string())?;
        }
        fs::write(
            root.join("dist/index.json"),
            format!("{}\n", serde_json::to_string_pretty(&index).unwrap()),
        )
        .map_err(|e| e.to_string())?;
    }

    Ok((index, archives))
}

fn main() {
    let cmd = env::args().nth(1).unwrap_or_default();
    let res = (|| -> Result<()> {
        match cmd.as_str() {
            "validate" => {
                let (index, _) = audit_and_pack(Path::new("."), false)?;
                let count = index["playbooks"].as_array().map(Vec::len).unwrap_or(0);
                println!("Validated {count} official routine blueprints across full variable matrices.");
                Ok(())
            }
            "build" => {
                let (index, archives) = audit_and_pack(Path::new("."), true)?;
                let count = index["playbooks"].as_array().map(Vec::len).unwrap_or(0);
                println!("Built {count} blueprint entries and {} deterministic .tar.zst packages in dist/.", archives.len());
                Ok(())
            }
            _ => Err("usage: playbooks-builder <validate|build>".into()),
        }
    })();
    if let Err(err) = res {
        eprintln!("playbooks-builder: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    #[test]
    fn playbooks_builder_matrix_validation_test() {
        let root = repo_root();
        let (index1, archives1) = audit_and_pack(&root, false).expect("first matrix audit");
        let (index2, archives2) = audit_and_pack(&root, false).expect("second matrix audit");
        let playbooks = index1["playbooks"].as_array().unwrap();
        assert_eq!(playbooks.len(), 12, "must contain all 12 official blueprints");
        assert_eq!(index1, index2, "index.json must be deterministic");
        assert_eq!(archives1.len(), 12);
        for (name, b1) in &archives1 {
            assert_eq!(b1, &archives2[name], "archive {name} must be bit-identical");
        }
    }
}
