//! Enforces the crate layering in `docs/architecture.md`:
//! - Core (`klang-protocol`, `klang-dsp`, `klang-pw`, `klang-config`) never depend on each other.
//! - Client (`klang-client`) depends only on `klang-protocol`.
//! - Effects (`klang-effects`) depends only on `klang-dsp`.
//! - Engine (`klang-engine`) depends only on Core and Effects crates.
//! - Ui (`klang-ui`) depends only on Core crates.
//! - App (`apps/*`) may depend on Core, Client, Effects, Engine, and Ui.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use cargo_metadata::{DependencyKind, MetadataCommand};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layer {
    Core,
    Client,
    Effects,
    Engine,
    Ui,
    App,
    Tool,
}

fn classify(relative: &Path) -> Option<Layer> {
    let parts: Vec<&str> = relative.iter().filter_map(|c| c.to_str()).collect();
    match parts.as_slice() {
        [
            "crates",
            "klang-alloc" | "klang-protocol" | "klang-dsp" | "klang-pw" | "klang-config",
        ] => Some(Layer::Core),
        ["crates", "klang-client"] => Some(Layer::Client),
        ["crates", "klang-effects" | "klang-plugin-host"] => Some(Layer::Effects),
        ["crates", "klang-engine"] => Some(Layer::Engine),
        ["crates", "klang-ui"] => Some(Layer::Ui),
        [
            "apps",
            "klangd" | "klang" | "klang-gui" | "klang-control" | "klang-desktop",
        ] => Some(Layer::App),
        ["xtask"] => Some(Layer::Tool),
        _ => None,
    }
}

fn allowed(from: Layer, to: Layer) -> bool {
    use Layer::{App, Client, Core, Effects, Engine, Tool, Ui};
    match from {
        Core => false,
        Client | Effects | Ui => to == Core,
        Engine => matches!(to, Core | Effects),
        App => matches!(to, Core | Client | Effects | Engine | Ui),
        Tool => true,
    }
}

pub(crate) fn run() -> Result<()> {
    let metadata = MetadataCommand::new()
        .no_deps()
        .exec()
        .context("running cargo metadata")?;
    let root = metadata.workspace_root.as_std_path();

    let mut layers = HashMap::new();
    let mut problems = Vec::new();
    for package in metadata.workspace_packages() {
        let dir = package
            .manifest_path
            .parent()
            .context("manifest path has no parent")?
            .as_std_path();
        let relative = dir.strip_prefix(root).unwrap_or(dir);
        match classify(relative) {
            Some(layer) => {
                layers.insert(package.name.as_str(), layer);
            }
            None => problems.push(format!(
                "{} ({}) is not in a known layer; add it to xtask/src/deps.rs",
                package.name,
                relative.display()
            )),
        }
    }

    for package in metadata.workspace_packages() {
        let Some(&from) = layers.get(package.name.as_str()) else {
            continue;
        };
        for dep in &package.dependencies {
            if matches!(
                from,
                Layer::Core | Layer::Client | Layer::Effects | Layer::Engine | Layer::Ui
            ) && dep.kind == DependencyKind::Normal
                && dep.name == "anyhow"
            {
                problems.push(format!(
                    "{} ({from:?}) is a library crate and must use `thiserror`, not `anyhow`",
                    package.name
                ));
            }
            if let Some(&to) = layers.get(dep.name.as_str())
                && !allowed(from, to)
            {
                problems.push(format!(
                    "{} ({from:?}) must not depend on {} ({to:?})",
                    package.name, dep.name
                ));
            }
            if from == Layer::Client
                && dep.name != "klang-protocol"
                && layers.contains_key(dep.name.as_str())
            {
                problems.push(format!(
                    "{} (Client) may only depend on klang-protocol, not {}",
                    package.name, dep.name
                ));
            }
            if from == Layer::Effects
                && dep.name != "klang-dsp"
                && layers.contains_key(dep.name.as_str())
            {
                problems.push(format!(
                    "{} (Effects) may only depend on klang-dsp, not {}",
                    package.name, dep.name
                ));
            }
            if from == Layer::Ui
                && !matches!(dep.name.as_str(), "klang-protocol" | "klang-dsp")
                && layers.contains_key(dep.name.as_str())
            {
                problems.push(format!(
                    "{} (Ui) may only depend on klang-protocol and klang-dsp, not {}",
                    package.name, dep.name
                ));
            }
        }
    }

    if !problems.is_empty() {
        bail!("crate layering violations:\n  {}", problems.join("\n  "));
    }
    println!("crate layering ok ({} crates)", layers.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_inward_layering() {
        assert!(!allowed(Layer::Core, Layer::Core));
        assert!(!allowed(Layer::Core, Layer::Engine));
        assert!(!allowed(Layer::Client, Layer::Engine));
        assert!(!allowed(Layer::Engine, Layer::Client));
        assert!(!allowed(Layer::Ui, Layer::Engine));
        assert!(allowed(Layer::Client, Layer::Core));
        assert!(allowed(Layer::Effects, Layer::Core));
        assert!(!allowed(Layer::Effects, Layer::Engine));
        assert!(allowed(Layer::Engine, Layer::Core));
        assert!(allowed(Layer::Engine, Layer::Effects));
        assert!(allowed(Layer::Ui, Layer::Core));
        assert!(allowed(Layer::App, Layer::Client));
        assert!(allowed(Layer::App, Layer::Effects));
        assert!(allowed(Layer::App, Layer::Engine));
    }

    #[test]
    fn classifies_workspace_crates() {
        assert_eq!(
            classify(Path::new("crates/klang-protocol")),
            Some(Layer::Core)
        );
        assert_eq!(classify(Path::new("crates/klang-dsp")), Some(Layer::Core));
        assert_eq!(classify(Path::new("crates/klang-pw")), Some(Layer::Core));
        assert_eq!(
            classify(Path::new("crates/klang-config")),
            Some(Layer::Core)
        );
        assert_eq!(
            classify(Path::new("crates/klang-client")),
            Some(Layer::Client)
        );
        assert_eq!(
            classify(Path::new("crates/klang-effects")),
            Some(Layer::Effects)
        );
        assert_eq!(
            classify(Path::new("crates/klang-engine")),
            Some(Layer::Engine)
        );
        assert_eq!(classify(Path::new("crates/klang-ui")), Some(Layer::Ui));
        assert_eq!(classify(Path::new("apps/klangd")), Some(Layer::App));
        assert_eq!(classify(Path::new("apps/klang")), Some(Layer::App));
        assert_eq!(classify(Path::new("apps/klang-gui")), Some(Layer::App));
        assert_eq!(classify(Path::new("apps/klang-control")), Some(Layer::App));
        assert_eq!(classify(Path::new("xtask")), Some(Layer::Tool));
        assert_eq!(classify(Path::new("crates/unknown")), None);
    }
}
