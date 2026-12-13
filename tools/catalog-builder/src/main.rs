use globset::Glob;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    env, fs,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, String>;

fn schema_budget(id: &str) -> u64 {
    match id {
        "homeassistant" => 900,
        "grafana" | "proxmox" => 920,
        "storage" => 820,
        "tailscale" => 780,
        _ => 1500,
    }
}

fn validate_manifest(v: &Value, tier: &str, filename: &str) -> Result<()> {
    let p = &v["plugin"];
    let id = p["id"].as_str().ok_or("missing id")?;
    if p["tier"] != tier || id != filename {
        return Err("tier or filename does not match plugin identity".into());
    }
    if tier == "official" {
        let slug = p["repo_slug"].as_str().unwrap_or("");
        if slug != format!("fenocroft/feno-mcp-{id}") {
            return Err("official repo_slug must equal fenocroft/feno-mcp-{id}".into());
        }
        let limit = schema_budget(id);
        if v["capabilities"]["estimated_schema_tokens"]
            .as_u64()
            .unwrap_or(0)
            > limit
        {
            return Err(format!("official schema token budget exceeds {limit}"));
        }
    }
    let caps = &v["capabilities"];
    if caps["roles"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x == "feno_chat")
        && caps["chat_platform"].as_str().unwrap_or("").is_empty()
    {
        return Err("feno_chat requires chat_platform".into());
    }
    let d = &v["distribution"];
    let pending = d["pending_first_release"].as_bool().unwrap();
    let official_image = format!("ghcr.io/fenocroft/feno-mcp-{id}");
    if let Some(repo) = d["oci_repository"].as_str() {
        if tier != "official" || d["kind"] != "native_binary" || repo != official_image {
            return Err("oci_repository must match the official native plugin repository".into());
        }
        if !pending && d["oci_image"].as_str().is_none() {
            return Err("dual releases require a pinned multi-architecture oci_image".into());
        }
    }
    let pinned = |s: &str| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && s.bytes().any(|b| b != b'0')
    };
    if let Some(archives) = d["archives"].as_object() {
        for archive in archives.values() {
            if !pinned(archive["sha256"].as_str().unwrap_or("")) {
                return Err("archive has invalid or placeholder digest".into());
            }
        }
    }
    if let Some(image) = d["oci_image"].as_str() {
        if d["kind"] == "remote_http" {
            return Err("remote HTTP plugins cannot advertise a local image".into());
        }
        if tier == "official" && !image.starts_with(&format!("{official_image}@sha256:")) {
            return Err("official image must match the plugin's GHCR repository".into());
        }
        if !image
            .rsplit_once("@sha256:")
            .is_some_and(|(name, hash)| !name.is_empty() && pinned(hash))
        {
            return Err("container image must be digest pinned".into());
        }
    }
    if !pending {
        if p["version"].as_str().is_none()
            || p["license"].as_str().is_none()
            || caps["mcp_protocol"].as_str().is_none()
            || caps["tool_count"].as_u64().is_none()
            || caps["estimated_schema_tokens"].as_u64().is_none()
        {
            return Err(
                "released entries require version, license, protocol and audited metrics".into(),
            );
        }
        match d["kind"].as_str().unwrap() {
            "native_binary"
                if d["binary_name"].as_str().is_none()
                    || d["archives"].as_object().is_none_or(|a| a.is_empty()) =>
            {
                return Err("released binary requires pinned archives and binary name".into())
            }
            "container_stdio" if d["oci_image"].as_str().is_none() => {
                return Err("released container requires pinned image".into())
            }
            "remote_http" if d["url"].as_str().is_none() => {
                return Err("remote server requires HTTPS URL".into())
            }
            _ => (),
        }
    }
    let command = v["config_template"]["command"].as_str().unwrap_or("");
    if tier != "official"
        && ["npx", "uvx", "node", "python", "python3"]
            .iter()
            .any(|x| command.rsplit('/').next() == Some(x))
        && d["kind"] != "container_stdio"
        && d["host_runtime_warning"] != true
    {
        return Err("third-party host runtime requires warning".into());
    }
    Ok(())
}

// Measure compact JSON just as the release helper does.
fn audit_snapshot(v: &Value, text: &str) -> Result<()> {
    let snapshot: Value =
        serde_json::from_str(text).map_err(|e| format!("invalid snapshot: {e}"))?;
    let tools = snapshot
        .as_array()
        .ok_or("snapshot must be a raw tool array")?;
    let mut names = HashSet::new();
    for tool in tools {
        let name = tool["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("snapshot tool missing name")?;
        if !tool["inputSchema"].is_object() {
            return Err(format!("tool {name} missing inputSchema object"));
        }
        if !names.insert(name) {
            return Err(format!("duplicate snapshot tool {name}"));
        }
    }
    let visible: Vec<_> = tools
        .iter()
        .filter(|t| !t["name"].as_str().unwrap().starts_with("feno_chat."))
        .collect();
    let tokens = serde_json::to_vec(&visible)
        .map_err(|e| e.to_string())?
        .len()
        .div_ceil(4) as u64;
    let limit = schema_budget(v["plugin"]["id"].as_str().unwrap_or(""));
    if tokens > limit {
        return Err(format!(
            "snapshot schema budget exceeds limit: {tokens} > {limit}"
        ));
    }
    let caps = &v["capabilities"];
    if caps["tool_count"].as_u64() != Some(visible.len() as u64)
        || caps["estimated_schema_tokens"].as_u64() != Some(tokens)
    {
        return Err(format!(
            "snapshot metrics mismatch: expected {} tools / {tokens} tokens",
            visible.len()
        ));
    }
    let policy = &v["policy_preset"];
    let compile = |field: &str| -> Result<Vec<globset::GlobMatcher>> {
        policy[field]
            .as_array()
            .ok_or("missing policy array")?
            .iter()
            .map(|p| {
                let s = p.as_str().ok_or("invalid policy glob")?;
                Ok(Glob::new(s)
                    .map_err(|e| format!("invalid {field} glob {s}: {e}"))?
                    .compile_matcher())
            })
            .collect()
    };
    let readonly = compile("readonly_tools")?;
    let autonomous = compile("autonomous")?;
    let approval = compile("require_approval")?;
    let deny = compile("deny")?;
    let id = v["plugin"]["id"].as_str().unwrap();
    for tool in visible {
        let name = tool["name"].as_str().unwrap();
        let full = format!("mcp.{id}.{name}");
        let is_readonly = tool["annotations"]["readOnlyHint"] == true;
        let ro = readonly.iter().any(|g| g.is_match(name));
        let auto = autonomous.iter().any(|g| g.is_match(&full));
        let gated = approval.iter().chain(&deny).any(|g| g.is_match(&full));
        if !is_readonly && (ro || auto) {
            return Err(format!(
                "non-readonly tool {name} matches readonly or autonomous policy"
            ));
        }
        if auto && !ro {
            return Err(format!("autonomous tool {name} is not in readonly_tools"));
        }
        if !is_readonly && !gated {
            return Err(format!(
                "non-readonly tool {name} requires approval or deny"
            ));
        }
    }
    Ok(())
}

fn build(root: &Path) -> Result<Value> {
    let schema: Value = serde_json::from_str(
        &fs::read_to_string(root.join("schema/plugin-manifest.schema.json"))
            .map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("schema: {e}"))?;
    let compiled = jsonschema::JSONSchema::compile(&schema).map_err(|e| e.to_string())?;
    let mut files = Vec::<(String, PathBuf)>::new();
    for tier in ["official", "verified", "community"] {
        for entry in fs::read_dir(root.join("plugins").join(tier)).map_err(|e| e.to_string())? {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.extension().is_some_and(|s| s == "toml") {
                files.push((tier.into(), path));
            }
        }
    }
    files.sort();
    let mut ids = HashSet::new();
    let mut plugins = Vec::new();
    for (tier, path) in files {
        let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let parsed: toml::Value =
            toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut v = serde_json::to_value(parsed).map_err(|e| e.to_string())?;
        if let Err(errors) = compiled.validate(&v) {
            return Err(format!(
                "{}: {}",
                path.display(),
                errors.map(|e| e.to_string()).collect::<Vec<_>>().join(", ")
            ));
        }
        validate_manifest(&v, &tier, path.file_stem().unwrap().to_str().unwrap())
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let id = v["plugin"]["id"].as_str().unwrap().to_owned();
        if !ids.insert(id.clone()) {
            return Err(format!("duplicate plugin ID: {id}"));
        }
        if tier == "official" {
            let snapshot = root.join("schemas/tools").join(format!("{id}.json"));
            match fs::read_to_string(&snapshot) {
                Ok(text) => {
                    audit_snapshot(&v, &text).map_err(|e| format!("{}: {e}", snapshot.display()))?
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        && v["distribution"]["pending_first_release"] == true =>
                {
                    // A pending plugin may not have built its first schema yet.
                }
                Err(e) => {
                    return Err(format!(
                        "{}: required official snapshot: {e}",
                        snapshot.display()
                    ))
                }
            }
        }
        let mut flat = v
            .as_object_mut()
            .unwrap()
            .remove("plugin")
            .unwrap()
            .as_object()
            .unwrap()
            .clone();
        flat.extend(v.as_object().unwrap().clone());
        plugins.push(Value::Object(flat));
    }
    plugins.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    let generated_at = env::var("CATALOG_GENERATED_AT").unwrap_or_else(|_| {
        fs::read_to_string(root.join("dist/index.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v["generated_at"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_owned())
    });
    Ok(json!({"generated_at":generated_at, "schema_version":1, "plugins":plugins}))
}
fn main() {
    let cmd = env::args().nth(1).unwrap_or_default();
    let result = (|| -> Result<()> {
        if !["validate", "build"].contains(&cmd.as_str()) {
            return Err("usage: catalog-builder <validate|build>".into());
        }
        let index = build(Path::new("."))?;
        if cmd == "build" {
            fs::create_dir_all("dist").map_err(|e| e.to_string())?;
            fs::write(
                "dist/index.json",
                format!("{}\n", serde_json::to_string_pretty(&index).unwrap()),
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        eprintln!("catalog-builder: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }
    fn sample() -> Value {
        json!({"plugin":{"id":"fixture", "tier":"official", "repo_slug":"fenocroft/feno-mcp-fixture", "version":"0.1.0", "license":"MIT"},
            "capabilities":{"roles":["tools"],"tool_count":1,"estimated_schema_tokens":1,"mcp_protocol":"2025-03-26"},
            "distribution":{"kind":"native_binary", "pending_first_release":false, "binary_name":"feno-mcp-fixture", "archives":{"x86_64-unknown-linux-musl":{"url":"https://example.com/fixture.tar.zst","sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}}},
            "config_template":{}, "policy_preset":{"readonly_tools":[],"autonomous":[],"require_approval":["mcp.fixture.*"],"deny":[]}})
    }
    fn tools() -> &'static str {
        r#"[{"name":"feno_chat.hidden","inputSchema":{}},{"name":"write","description":"café","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":false}}]"#
    }
    // Independent assertions below check the helper-compatible UTF-8 measurement.
    fn set_metrics(v: &mut Value, snapshot: &str) {
        let mut p = Command::new("python3").args(["-c", "import json,sys; a=json.load(sys.stdin); v=[t for t in a if not t['name'].startswith('feno_chat.')]; print(len(v), (len(json.dumps(v,ensure_ascii=False,separators=(',',':')).encode())+3)//4)"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        p.stdin
            .take()
            .unwrap()
            .write_all(snapshot.as_bytes())
            .unwrap();
        let o = p.wait_with_output().unwrap();
        let binding = String::from_utf8(o.stdout).unwrap();
        let mut nums = binding
            .split_whitespace()
            .map(|s| s.parse::<u64>().unwrap());
        v["capabilities"]["tool_count"] = json!(nums.next().unwrap());
        v["capabilities"]["estimated_schema_tokens"] = json!(nums.next().unwrap());
    }
    #[test]
    fn catalog_sorted_and_flat() {
        let index = build(&root()).unwrap();
        let plugins = index["plugins"].as_array().unwrap();
        assert!(plugins
            .windows(2)
            .all(|w| w[0]["id"].as_str() < w[1]["id"].as_str()));
        assert!(plugins.iter().all(|p| p.get("plugin").is_none()
            && p["distribution"]["pending_first_release"].is_boolean()));
    }
    #[test]
    fn released_entry_and_snapshot_are_audited() {
        let mut v = sample();
        set_metrics(&mut v, tools());
        assert_eq!(v["capabilities"]["tool_count"], 1);
        assert_eq!(v["capabilities"]["estimated_schema_tokens"], 28);
        assert!(validate_manifest(&v, "official", "fixture").is_ok());
        assert!(audit_snapshot(&v, tools()).is_ok());
        v["capabilities"]["tool_count"] = json!(2);
        assert!(audit_snapshot(&v, tools())
            .unwrap_err()
            .contains("metrics mismatch"));
        set_metrics(&mut v, tools());
        v["policy_preset"]["readonly_tools"] = json!(["*"]);
        assert!(audit_snapshot(&v, tools())
            .unwrap_err()
            .contains("non-readonly"));
        v["policy_preset"]["readonly_tools"] = json!([]);
        v["policy_preset"]["require_approval"] = json!([]);
        assert!(audit_snapshot(&v, tools())
            .unwrap_err()
            .contains("requires approval"));
    }
    #[test]
    fn empty_visible_and_readonly_policy() {
        let mut v = sample();
        let empty = r#"[{"name":"feno_chat.x","inputSchema":{}}]"#;
        set_metrics(&mut v, empty);
        assert_eq!(v["capabilities"]["tool_count"], 0);
        assert_eq!(v["capabilities"]["estimated_schema_tokens"], 1);
        assert!(audit_snapshot(&v, empty).is_ok());
        let ro = r#"[{"name":"get_x","inputSchema":{},"annotations":{"readOnlyHint":true}}]"#;
        set_metrics(&mut v, ro);
        v["policy_preset"]["readonly_tools"] = json!(["get_*"]);
        v["policy_preset"]["autonomous"] = json!(["mcp.fixture.get_*"]);
        assert!(audit_snapshot(&v, ro).is_ok());
        assert!(audit_snapshot(&v, r#"[{"name":"get_x"}]"#).is_err());
    }
    #[test]
    fn dual_release_needs_both_native_and_matching_oci_pins() {
        let mut entry = sample();
        set_metrics(&mut entry, tools());
        let repo = "ghcr.io/fenocroft/feno-mcp-fixture";
        entry["distribution"]["oci_repository"] = json!(repo);
        let check = |v: &Value| validate_manifest(v, "official", "fixture");
        assert!(check(&entry).is_err());
        entry["distribution"]["pending_first_release"] = json!(true);
        assert!(check(&entry).is_ok());
        entry["distribution"]["pending_first_release"] = json!(false);
        for pin in [
            format!("{repo}:latest"),
            format!("{repo}@sha256:{}", "0".repeat(64)),
            format!("{repo}-other@sha256:{}", "a".repeat(64)),
            format!("{repo}:v0.1.0@sha256:{}", "a".repeat(64)),
        ] {
            entry["distribution"]["oci_image"] = json!(pin);
            assert!(check(&entry).is_err());
        }
        entry["distribution"]["oci_image"] = json!(format!("{repo}@sha256:{}", "a".repeat(64)));
        assert!(check(&entry).is_ok());
        entry["distribution"]["archives"] = json!({});
        assert!(check(&entry).is_err());
    }

    #[test]
    fn homelab_budgets_enforce_manifest_and_snapshot_boundaries() {
        for (id, limit) in [
            ("homeassistant", 900),
            ("grafana", 920),
            ("proxmox", 920),
            ("storage", 820),
            ("tailscale", 780),
        ] {
            let mut v = sample();
            v["plugin"]["id"] = json!(id);
            v["plugin"]["repo_slug"] = json!(format!("fenocroft/feno-mcp-{id}"));
            v["capabilities"]["estimated_schema_tokens"] = json!(limit);
            assert!(validate_manifest(&v, "official", id).is_ok());
            v["capabilities"]["estimated_schema_tokens"] = json!(limit + 1);
            assert!(validate_manifest(&v, "official", id).is_err());
            let make_snapshot = |padding: usize| {
                json!([{"name":"read", "inputSchema":{}, "annotations":{"readOnlyHint":true}, "description":"x".repeat(padding)}]).to_string()
            };
            let base = make_snapshot(0).len();
            let snapshot = make_snapshot(limit as usize * 4 - base);
            v["capabilities"]["tool_count"] = json!(1);
            v["capabilities"]["estimated_schema_tokens"] = json!(limit);
            assert!(audit_snapshot(&v, &snapshot).is_ok());
            let over = make_snapshot(limit as usize * 4 - base + 1);
            assert!(audit_snapshot(&v, &over).unwrap_err().contains("budget"));
        }
    }
    #[test]
    fn namespace_budget_and_pins() {
        let mut v = sample();
        v["plugin"]["repo_slug"] = json!("fenocroft/feno-mcp-other");
        assert!(validate_manifest(&v, "official", "fixture").is_err());
        v["plugin"]["repo_slug"] = json!("fenocroft/feno-mcp-fixture");
        v["capabilities"]["estimated_schema_tokens"] = json!(2501);
        assert!(validate_manifest(&v, "official", "fixture").is_err());
        v["capabilities"]["estimated_schema_tokens"] = json!(1);
        v["distribution"]["oci_image"] = json!("example/image:latest");
        assert!(validate_manifest(&v, "official", "fixture").is_err());
        v["distribution"]
            .as_object_mut()
            .unwrap()
            .remove("oci_image");
        v["distribution"]["archives"]["x86_64-unknown-linux-musl"]["sha256"] =
            json!("0".repeat(64));
        assert!(validate_manifest(&v, "official", "fixture").is_err());
    }
    #[test]
    fn build_released_manifest_requires_and_accepts_snapshot() {
        let temp = env::temp_dir().join(format!("feno-released-test-{}", std::process::id()));
        for tier in ["official", "verified", "community"] {
            fs::create_dir_all(temp.join("plugins").join(tier)).unwrap();
        }
        fs::create_dir_all(temp.join("schema")).unwrap();
        fs::create_dir_all(temp.join("schemas/tools")).unwrap();
        fs::copy(
            root().join("schema/plugin-manifest.schema.json"),
            temp.join("schema/plugin-manifest.schema.json"),
        )
        .unwrap();
        // The digest is the real SHA-256 of fixture bytes "abc", not an upstream pin.
        let input = r#"
[plugin]
id="fixture"
name="Fixture"
tier="official"
repo_slug="fenocroft/feno-mcp-fixture"
version="0.1.0"
license="MIT"
description="Released test fixture"
categories=[]
[capabilities]
roles=["tools"]
mcp_protocol="2025-03-26"
supports_live_edits=false
events=[]
tool_count=0
estimated_schema_tokens=1
[distribution]
kind="native_binary"
pending_first_release=false
binary_name="feno-mcp-fixture"
[distribution.archives.x86_64-unknown-linux-musl]
url="https://github.com/fenocroft/feno-mcp-fixture/releases/download/v0.1.0/feno-mcp-fixture-v0.1.0-x86_64-unknown-linux-musl.tar.zst"
sha256="ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
[config_template]
transport="stdio"
args=[]
env_passthrough=[]
required_host_env={}
[policy_preset]
readonly_tools=[]
autonomous=[]
require_approval=["mcp.fixture.*"]
deny=[]
"#;
        fs::write(temp.join("plugins/official/fixture.toml"), input).unwrap();
        assert!(build(&temp)
            .unwrap_err()
            .contains("required official snapshot"));
        fs::write(temp.join("schemas/tools/fixture.json"), "[]").unwrap();
        let index = build(&temp).unwrap();
        assert_eq!(
            index["plugins"][0]["distribution"]["pending_first_release"],
            false
        );
        assert_eq!(
            index["plugins"][0]["distribution"]["archives"]["x86_64-unknown-linux-musl"]["sha256"],
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        fs::remove_dir_all(temp).unwrap();
    }
    #[test]
    fn rejects_duplicate_ids() {
        let temp = env::temp_dir().join(format!("feno-catalog-test-{}", std::process::id()));
        for tier in ["official", "verified", "community"] {
            fs::create_dir_all(temp.join("plugins").join(tier)).unwrap();
        }
        fs::create_dir_all(temp.join("schema")).unwrap();
        fs::copy(
            root().join("schema/plugin-manifest.schema.json"),
            temp.join("schema/plugin-manifest.schema.json"),
        )
        .unwrap();
        let input = r#"[plugin]
id="fixture"
name="Fixture"
tier="community"
description="Test"
categories=[]
[capabilities]
roles=[]
supports_live_edits=false
events=[]
[distribution]
kind="container_stdio"
pending_first_release=true
[config_template]
transport="stdio"
args=[]
env_passthrough=[]
required_host_env={}
[policy_preset]
readonly_tools=[]
autonomous=[]
require_approval=[]
deny=[]
"#;
        fs::write(temp.join("plugins/community/fixture.toml"), input).unwrap();
        fs::write(
            temp.join("plugins/verified/fixture.toml"),
            input.replace("community", "verified"),
        )
        .unwrap();
        let err = build(&temp).unwrap_err();
        fs::remove_dir_all(&temp).unwrap();
        assert!(err.contains("duplicate plugin ID"), "{err}");
    }
}
