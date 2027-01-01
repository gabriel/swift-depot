//! Read the build system's evaluated target graph, never guess dependencies
//! by matching Swift source text. Unknown layouts simply yield no candidates.
use super::super::Build;
use super::{Layout, Recipe, module_name};
use crate::{
    pins::Pin,
    swiftpm::{self, Input},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use std::process::Command;

#[derive(Default)]
struct BuildGraph {
    projects: Vec<Value>,
    targets: HashMap<String, Value>,
    roots: Vec<String>,
}

impl BuildGraph {
    fn read(build: &Build, packages: &Path, temp: &Path) -> Result<Self> {
        let mut graph = Self::default();
        if matches!(build.input, Input::Xcode { .. }) {
            let mut cmd = build
                .input
                .xcode_command(packages)?
                .context("missing Xcode command")?;
            // Index settings ask Xcode for its evaluated PIF without running
            // the app's compile, link or script phases.
            let dd = temp.join("Index");
            cmd.arg("-derivedDataPath")
                .arg(&dd)
                .arg("-disableAutomaticPackageResolution")
                .args(super::stage::arguments(&build.input)?)
                .args(["-showBuildSettingsForIndex", "-json"]);
            let names: BTreeMap<String, serde::de::IgnoredAny> = capture(cmd)?;
            let cache = dd.join("Build/Intermediates.noindex/XCBuildData");
            for kind in ["project", "target"] {
                for item in fs::read_dir(cache.join("PIFCache").join(kind))? {
                    let item = item?;
                    let name = item.file_name();
                    if let Some(id) = name.to_str().and_then(|s| s.strip_suffix("-json"))
                        && item.file_type()?.is_file()
                    {
                        graph.push(kind, id, serde_json::from_slice(&fs::read(item.path())?)?);
                    }
                }
            }
            // Xcode can finish the query before its optional build request
            // appears. The index response already identifies the targets.
            for entry in fs::read_dir(cache)? {
                let request = entry?.path().join("build-request.json");
                if request.is_file() {
                    graph.roots.extend(configured_targets(&fs::read(request)?)?);
                }
            }
            if graph.roots.is_empty() {
                graph.roots = graph
                    .targets
                    .values()
                    .filter_map(|t| {
                        let name = t["name"].as_str()?;
                        let id = t["guid"].as_str()?;
                        (names.contains_key(name)
                            || names.contains_key(name.strip_suffix("-product")?))
                        .then(|| id.to_owned())
                    })
                    .collect();
            }
        } else if let Input::Package {
            directory,
            scheme,
            extra,
            ..
        } = &build.input
        {
            let cmd = package_pif_command(directory, packages);
            let pif: Vec<Value> = capture(cmd)?;
            for mut item in pif {
                let data = item["contents"].take();
                if let (Some(kind), Some(id)) = (item["type"].as_str(), item["signature"].as_str())
                {
                    graph.push(kind, id, data);
                }
            }
            if let Some(scheme) = scheme {
                // Xcode index queries on a package scheme may return an empty
                // dictionary. The SwiftPM PIF contains its actual product.
                let product = format!("{scheme}-product");
                graph.roots.extend(graph.targets.values().filter_map(|t| {
                    let id = t["guid"].as_str()?;
                    (t["name"] == product && !id.ends_with("-dynamic")).then(|| id.to_owned())
                }));
            }
            let mut args = extra.iter();
            while let Some(arg) = args.next() {
                let arg = arg.to_str().context("invalid argument")?;
                let (flag, value) = arg
                    .split_once('=')
                    .map_or((arg, None), |(k, v)| (k, Some(v)));
                if matches!(flag, "--product" | "--target") {
                    let name = value
                        .or_else(|| args.next()?.to_str())
                        .context("missing selection")?;
                    let selected = if flag == "--target" {
                        name.to_owned()
                    } else {
                        format!("{name}-product")
                    };
                    graph.roots.extend(graph.targets.values().filter_map(|t| {
                        let id = t["guid"].as_str()?;
                        (t["name"] == selected && !id.ends_with("-dynamic")).then(|| id.to_owned())
                    }));
                    ensure!(!graph.roots.is_empty(), "unknown package product");
                }
            }
            if graph.roots.is_empty() {
                graph.roots.push("ALL-EXCLUDING-TESTS".into());
            }
        }
        ensure!(!graph.roots.is_empty(), "native plan has no roots");
        Ok(graph)
    }

    fn push(&mut self, kind: &str, id: &str, record: Value) {
        match kind {
            "project" => self.projects.push(record),
            "target" => {
                self.targets.insert(id.to_owned(), record);
            }
            _ => (),
        }
    }
}

fn configured_targets(request: &[u8]) -> Result<Vec<String>> {
    let data: Value = match serde_json::from_slice(request) {
        Ok(data) => data,
        // An empty or partial write is equivalent to an absent build request.
        // Discard it entirely and use the completed index response instead.
        Err(err) if err.is_eof() => return Ok(vec![]),
        Err(err) => return Err(err.into()),
    };
    Ok(data["configuredTargets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["guid"].as_str().map(str::to_owned))
        .collect())
}

fn package_pif_command(directory: &Path, packages: &Path) -> Command {
    let mut cmd = Command::new("swift");
    cmd.args(["package", "--build-system", "swiftbuild", "--package-path"])
        .arg(directory)
        .arg("--scratch-path")
        .arg(packages)
        .args(["--force-resolved-versions", "dump-pif"]);
    cmd
}

pub(super) fn capture<T: serde::de::DeserializeOwned>(mut cmd: Command) -> Result<T> {
    swiftpm::configure_native(&mut cmd)?;
    let output = cmd.output()?;
    if !output.status.success() {
        // Keep planner failures actionable without allowing an unexpectedly
        // large child-process diagnostic to flood CLI output or CI logs.
        let start = output.stderr.len().saturating_sub(8192);
        let details = String::from_utf8_lossy(&output.stderr[start..]);
        anyhow::bail!(
            "native package planning failed ({}){}\n{}",
            output.status,
            if start > 0 { " (stderr tail)" } else { "" },
            details.trim()
        );
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct Jobs {
    pub recipes: Vec<Recipe>,
    pub products: Vec<Product>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Product {
    pub identity: String,
    pub name: String,
    pub modules: BTreeSet<String>,
}

struct Node<'a> {
    pin: &'a Pin,
    target: &'a Value,
    project: &'a Value,
}

// Resolve every reachable product and target to the checkout that owns it.
// A local project, missing edge, ambiguous GUID or plugin is not reusable.
fn dependencies<'a>(
    graph: &HashMap<&str, Node<'a>>,
    root: &'a str,
) -> Option<BTreeMap<String, String>> {
    let mut pins = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        let node = graph.get(id)?;
        pins.insert(node.pin.identity.clone(), node.pin.source_id());
        if id.starts_with("PACKAGE-RESOURCE:") {
            // The original target still builds its own bundle from source.
            continue;
        }
        if !(id.starts_with("PACKAGE-TARGET:") || id.starts_with("PACKAGE-PRODUCT:")) {
            return None;
        }
        for dependency in node.target["dependencies"].as_array()? {
            let edge = dependency["guid"].as_str()?;
            pending.push(edge);
        }
    }
    Some(pins)
}

pub(super) fn manifest(name: &std::ffi::OsStr) -> bool {
    let name = name.as_encoded_bytes().to_ascii_lowercase();
    name == b"package.swift" || name.starts_with(b"package@swift-") && name.ends_with(b".swift")
}

fn tools_version(raw: &str) -> Option<(u32, u32)> {
    let line = raw
        .lines()
        .next()?
        .strip_prefix("// swift-tools-version:")?;
    let mut fields = line.trim().split('.');
    Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
}

// Only a generated manifest needs the binary target API. The source
// compilation always runs under the original manifest and language version.
pub(super) fn overlay_manifest(raw: &str, overlay: &str) -> String {
    match (tools_version(raw), raw.split_once('\n')) {
        (Some((5, 0..=2)), Some((_, body))) => {
            format!("// swift-tools-version:5.3\n{body}\n{overlay}")
        }
        _ => format!("{raw}\n{overlay}"),
    }
}

// Only conventional manifests that can accept the generated targets.
pub(super) fn compatible(checkout: &Path) -> Result<bool> {
    if checkout.join("SwiftDepot").symlink_metadata().is_ok() {
        return Ok(false);
    }
    let mut found = false;
    for item in fs::read_dir(checkout)? {
        let item = item?;
        let name = item.file_name();
        if !manifest(&name) || name.as_encoded_bytes().starts_with(b"Package@swift-5.") {
            continue;
        }
        let raw = fs::read_to_string(item.path())?;
        if !item.file_type()?.is_file()
            || tools_version(&raw).is_none_or(|v| v < (5, 0))
            || !(raw.contains("let package ") || raw.contains("var package "))
            || [
                "traits:",
                ".macro(",
                ".plugin(",
                "ProcessInfo.processInfo.environment",
                "Context.environment",
                "getenv(",
            ]
            .iter()
            .any(|s| raw.contains(s))
        {
            return Ok(false);
        }
        found |= name == "Package.swift";
    }
    Ok(found)
}

// A target with resources keeps its source directory and original resource
// rules. Locate the evaluated source group even for a custom target path.
fn layout(node: &Node<'_>) -> Option<Layout> {
    if !matches!(
        node.target["productTypeIdentifier"].as_str(),
        Some("org.swift.product-type.library.static" | "com.apple.product-type.objfile")
    ) {
        return None;
    }
    let phase = node.target["buildPhases"]
        .as_array()?
        .iter()
        .find(|p| p["type"] == "com.apple.buildphase.sources")?;
    // Documentation catalogs and other inputs can precede Swift files.
    let references = phase["buildFiles"]
        .as_array()?
        .iter()
        .filter_map(|f| f["fileReference"].as_str())
        .collect::<BTreeSet<_>>();
    let groups = node.project["groupTree"]["children"].as_array()?;
    let source = groups.iter().find(|g| {
        g["type"] == "group"
            && g["children"].as_array().is_some_and(|files| {
                files.iter().any(|f| {
                    f["fileType"] == "sourcecode.swift"
                        && f["guid"].as_str().is_some_and(|id| references.contains(id))
                })
            })
    })?;
    let edges = node.target["dependencies"].as_array()?;
    if !edges.iter().any(|e| {
        e["guid"]
            .as_str()
            .is_some_and(|s| s.starts_with("PACKAGE-RESOURCE:"))
    }) {
        return Some(Layout::Link);
    }
    let root = Path::new(node.project["projectDirectory"].as_str()?);
    let source = Path::new(source["path"].as_str()?).canonicalize().ok()?;
    let path = source.strip_prefix(root.canonicalize().ok()?).ok()?;
    if path.as_os_str().is_empty()
        || !path
            .components()
            .all(|p| matches!(p, std::path::Component::Normal(_)))
    {
        return None;
    }
    Some(Layout::Resources(path.to_owned()))
}

fn project_pin<'a>(guid: &str, pins: &'a [Pin]) -> Option<&'a Pin> {
    let id = guid.strip_prefix("PACKAGE:")?;
    pins.iter()
        .find(|pin| pin.identity == id || pin.location() == id)
}

fn product_name(target: &Value) -> Option<&str> {
    let name = target["name"].as_str()?;
    let guid = target["guid"].as_str()?;
    // Xcode 26 emits the product name without SwiftPM's -product suffix.
    // Match its complete GUID first so a real product ending in -product
    // keeps that suffix.
    if guid.strip_prefix("PACKAGE-PRODUCT:") == Some(name) {
        Some(name)
    } else {
        name.strip_suffix("-product")
    }
}

pub(super) fn discover(build: &Build, packages: &Path, pins: &[Pin], temp: &Path) -> Result<Jobs> {
    let pif = BuildGraph::read(build, packages, temp)?;
    let mut graph = HashMap::new();
    let mut eligible = BTreeSet::new();
    let mut visited = BTreeSet::new();
    for project in &pif.projects {
        let Some(pin) = project["guid"]
            .as_str()
            .and_then(|id| project_pin(id, pins))
        else {
            continue;
        };
        let id = pin.identity.as_str();
        let checkout = packages.join("checkouts").join(pin.name());
        let dir = Path::new(
            project["projectDirectory"]
                .as_str()
                .context("missing directory")?,
        );
        ensure!(
            dir.canonicalize()? == checkout.canonicalize()?,
            "unexpected package directory"
        );
        ensure!(visited.insert(id), "multiple build plans for a package");
        if compatible(&checkout)? {
            eligible.insert(id);
        }
        for signature in project["targets"]
            .as_array()
            .context("expected package targets")?
        {
            let target = pif
                .targets
                .get(signature.as_str().context("expected signature")?)
                .context("missing target")?;
            let guid = target["guid"].as_str().context("missing target identity")?;
            ensure!(
                graph
                    .insert(
                        guid,
                        Node {
                            pin,
                            target,
                            project
                        }
                    )
                    .is_none(),
                "duplicate package target"
            );
        }
    }
    // Walk through local app/package targets to the first remote library
    // products. Let Swift Build order their transitive targets in one batch.
    let targets: HashMap<_, _> = pif
        .targets
        .values()
        .filter_map(|t| Some((t["guid"].as_str()?, t)))
        .collect();
    let mut pending: Vec<_> = pif.roots.iter().map(String::as_str).collect();
    let mut seen = BTreeSet::new();
    let mut recipes = BTreeMap::new();
    let mut products = vec![];
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        if let Some(node) = graph.get(id)
            && node.target["type"] == "packageProduct"
        {
            let Some(name) = product_name(node.target) else {
                continue;
            };
            let mut modules = BTreeSet::new();
            let mut stack = vec![id];
            let mut visited = BTreeSet::new();
            while let Some(guid) = stack.pop() {
                if !visited.insert(guid) {
                    continue;
                }
                let Some(dep) = graph.get(guid) else { continue };
                stack.extend(edges(dep.target));
                let Some(module) = guid.strip_prefix("PACKAGE-TARGET:") else {
                    continue;
                };
                if !eligible.contains(dep.pin.identity.as_str())
                    || !module_name(module)
                    || dep.target["name"] != module
                {
                    continue;
                }
                if let Some(layout) = layout(dep)
                    && let Some(inputs) = dependencies(&graph, guid)
                {
                    modules.insert(module.to_owned());
                    recipes.entry(module).or_insert(Recipe {
                        identity: dep.pin.identity.clone(),
                        module: module.to_owned(),
                        layout,
                        inputs,
                    });
                }
            }
            if !modules.is_empty() {
                products.push(Product {
                    identity: node.pin.identity.clone(),
                    name: name.to_owned(),
                    modules,
                });
            }
        } else if let Some(t) = targets.get(id) {
            pending.extend(edges(t));
        }
    }
    products.sort_by(|a, b| (&a.identity, &a.name).cmp(&(&b.identity, &b.name)));
    Ok(Jobs {
        recipes: recipes.into_values().collect(),
        products,
    })
}

fn edges(target: &Value) -> impl Iterator<Item = &str> {
    target["dependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|edge| edge["guid"].as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_node(product_type: &str, file_type: &str) -> Result<(Pin, Value, Value)> {
        let pin = crate::pins::parse(
            br#"{"version":3,"pins":[{"identity":"kit","kind":"remoteSourceControl","location":"https://example.invalid/kit.git","state":{"revision":"0123456789012345678901234567890123456789"}}]}"#,
        )?
        .remove(0);
        let target = serde_json::json!({
            "guid": "PACKAGE-TARGET:Kit", "name": "Kit",
            "productTypeIdentifier": product_type,
            "dependencies": [],
            "buildPhases": [{"type":"com.apple.buildphase.sources",
                "buildFiles":[{"fileReference":"swift-file"}]}]
        });
        let project = serde_json::json!({"groupTree":{"children":[{"type":"group",
            "path":"Sources/Kit", "children":[{"guid":"swift-file", "fileType":file_type}]}]}});
        Ok((pin, target, project))
    }

    #[test]
    fn unfinished_index_requests_do_not_supply_partial_roots() -> Result<()> {
        let complete = br#"{"configuredTargets":[{"guid":"A"},{"guid":"B"}]}"#;
        assert_eq!(configured_targets(complete)?, ["A", "B"]);
        assert!(configured_targets(b"")?.is_empty());
        assert!(configured_targets(&complete[..complete.len() - 1])?.is_empty());
        assert!(configured_targets(b"{!}").is_err());
        Ok(())
    }

    #[test]
    fn package_projects_match_exact_identity_or_location() -> Result<()> {
        let pin = crate::pins::parse(
            br#"{"version":3,"pins":[{"identity":"kit","kind":"remoteSourceControl","location":"https://example.invalid/kit.git","state":{"revision":"0123456789012345678901234567890123456789"}}]}"#,
        )?
        .remove(0);
        assert_eq!(
            project_pin("PACKAGE:kit", std::slice::from_ref(&pin))
                .unwrap()
                .identity,
            "kit"
        );
        assert_eq!(
            project_pin("PACKAGE:https://example.invalid/kit.git", &[pin])
                .unwrap()
                .identity,
            "kit"
        );
        Ok(())
    }

    #[test]
    fn product_names_support_swiftpm_and_xcode_26_guids() {
        let modern = serde_json::json!({
            "guid":"PACKAGE-PRODUCT:revision-kit_Kit.Kit", "name":"Kit-product"
        });
        assert_eq!(product_name(&modern), Some("Kit"));
        let legacy = serde_json::json!({"guid":"PACKAGE-PRODUCT:Kit", "name":"Kit"});
        assert_eq!(product_name(&legacy), Some("Kit"));
        let suffixed =
            serde_json::json!({"guid":"PACKAGE-PRODUCT:Photo-product", "name":"Photo-product"});
        assert_eq!(product_name(&suffixed), Some("Photo-product"));
    }

    #[test]
    fn legacy_object_files_require_swift_sources_and_dynamic_targets_are_rejected() -> Result<()> {
        let (swift_pin, swift_objfile, swift_project) =
            fixture_node("com.apple.product-type.objfile", "sourcecode.swift")?;
        let node = Node {
            pin: &swift_pin,
            target: &swift_objfile,
            project: &swift_project,
        };
        assert!(layout(&node).is_some());

        let (_, c_objfile, c_project) =
            fixture_node("com.apple.product-type.objfile", "sourcecode.c.c")?;
        let c_node = Node {
            pin: node.pin,
            target: &c_objfile,
            project: &c_project,
        };
        assert!(layout(&c_node).is_none());

        let (_, dynamic, dynamic_project) =
            fixture_node("com.apple.product-type.framework", "sourcecode.swift")?;
        let dynamic_node = Node {
            pin: node.pin,
            target: &dynamic,
            project: &dynamic_project,
        };
        assert!(layout(&dynamic_node).is_none());
        Ok(())
    }

    #[test]
    fn capture_includes_bounded_native_stderr() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf 'begin%09000dplanner detail' 0 >&2; exit 7"]);
        let error = capture::<Value>(command).unwrap_err().to_string();
        assert!(error.contains("native package planning failed (exit status: 7)"));
        assert!(error.contains("stderr tail"));
        assert_eq!(error.lines().last().unwrap().len(), 8192);
        assert!(error.ends_with("planner detail"));
    }

    #[test]
    fn package_pif_explicitly_selects_swiftbuild() {
        let command = package_pif_command(Path::new("package"), Path::new("scratch"));
        let args = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--build-system", "swiftbuild"])
        );
        assert_eq!(args.last().map(String::as_str), Some("dump-pif"));
    }

    #[test]
    fn binary_target_api_is_enabled_only_in_the_generated_manifest() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let manifest = dir.path().join("Package.swift");
        for (version, expected) in [
            ("5.0", "5.3"),
            ("5.2", "5.3"),
            ("5.9", "5.9"),
            ("6.3", "6.3"),
        ] {
            let original = format!("// swift-tools-version:{version}\nlet package = Package()");
            fs::write(&manifest, &original)?;
            assert!(compatible(dir.path())?);
            let overlay = overlay_manifest(&original, "// generated");
            assert_eq!(
                overlay,
                format!("// swift-tools-version:{expected}\nlet package = Package()\n// generated")
            );
            assert_eq!(fs::read_to_string(&manifest)?, original);
        }
        Ok(())
    }

    #[test]
    fn opaque_manifests_and_existing_generated_paths_are_skipped() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let manifest = dir.path().join("Package.swift");
        let base = "// swift-tools-version:6.3\nlet package = Package()";
        for expr in [
            ".macro(",
            ".plugin(",
            "traits:",
            "ProcessInfo.processInfo.environment",
            "getenv(",
        ] {
            fs::write(&manifest, format!("{base}\n{expr}"))?;
            assert!(!compatible(dir.path())?);
        }
        fs::write(&manifest, base)?;
        fs::create_dir(dir.path().join("SwiftDepot"))?;
        assert!(!compatible(dir.path())?);
        Ok(())
    }
}
