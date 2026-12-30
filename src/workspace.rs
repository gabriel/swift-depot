//! Resolve Xcode workspace references without putting checkout-specific
//! absolute paths into the graph. The XML itself already identifies each
//! project's location and order.
use crate::local::Packages;
use crate::store::key;
use anyhow::{Context, Result, bail, ensure};
use roxmltree::{Document, Node};
use std::fs;
use std::path::{Path, PathBuf};

pub fn is_workspace(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("xcworkspace"))
}

pub fn schemes(container: &Path, inputs: &mut Vec<String>) -> Result<()> {
    let directory = container.join("xcshareddata/xcschemes");
    if !directory.try_exists()? {
        return Ok(());
    }
    let mut files = fs::read_dir(directory)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    files.sort_unstable();
    for file in files {
        if file
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("xcscheme"))
        {
            let bytes = fs::read(&file).with_context(|| format!("reading {}", file.display()))?;
            inputs.push(key(&[
                b"scheme",
                file.file_name().unwrap().as_encoded_bytes(),
                &bytes,
            ]));
        }
    }
    Ok(())
}

fn location(location: &str, container: &Path, group: &Path) -> Result<PathBuf> {
    let (kind, value) = location
        .split_once(':')
        .context("invalid Xcode workspace location")?;
    let path = Path::new(value);
    match kind {
        "group" if path.is_relative() => Ok(group.join(path)),
        "container" if path.is_relative() => Ok(container.join(path)),
        "absolute" if path.is_absolute() => Ok(path.to_owned()),
        "self" if value.is_empty() => Ok(container.to_owned()),
        _ => bail!("unsupported Xcode workspace location {location}"),
    }
}

fn projects(
    node: Node,
    container: &Path,
    group: &Path,
    inputs: &mut Vec<String>,
    locals: &mut Packages,
) -> Result<()> {
    for child in node.children().filter(Node::is_element) {
        match child.tag_name().name() {
            "Group" => {
                let base = location(
                    child.attribute("location").unwrap_or("group:"),
                    container,
                    group,
                )?;
                projects(child, container, &base, inputs, locals)?;
            }
            "FileRef" => {
                let path = location(
                    child
                        .attribute("location")
                        .context("missing workspace file location")?,
                    container,
                    group,
                )?;
                if path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("xcodeproj"))
                {
                    let file = path.join("project.pbxproj");
                    let bytes =
                        fs::read(&file).with_context(|| format!("reading {}", file.display()))?;
                    inputs.push(key(&[b"project", &bytes]));
                    locals.project(&file, &bytes)?;
                    schemes(&path, inputs)?;
                } else {
                    ensure!(
                        !is_workspace(&path)
                            && !path.ends_with("Package.swift")
                            && !(path.is_dir() && path.join("Package.swift").try_exists()?),
                        "nested workspaces and local packages require native resolution: {}",
                        path.display()
                    );
                }
            }
            other => bail!("unsupported Xcode workspace element {other}"),
        }
    }
    Ok(())
}

pub fn inputs(file: &Path, xml: &[u8], locals: &mut Packages) -> Result<Vec<String>> {
    let workspace = file.parent().unwrap();
    let container = workspace.parent().context("missing workspace parent")?;
    let doc = Document::parse(std::str::from_utf8(xml)?)
        .with_context(|| format!("parsing {}", file.display()))?;
    let root = doc.root_element();
    ensure!(
        root.has_tag_name("Workspace"),
        "expected an Xcode Workspace"
    );
    let mut inputs = vec![String::from("xcworkspace-v1")];
    projects(root, container, container, &mut inputs, locals)?;
    ensure!(inputs.len() > 1, "workspace contains no Xcode projects");
    inputs.push(String::from("workspace-schemes"));
    schemes(workspace, &mut inputs)?;
    Ok(inputs)
}
