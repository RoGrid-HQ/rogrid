use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

const RUNTIME_INIT: &str = include_str!("../../assets/runtime/init.luau");
const RUNTIME_VALIDATORS: &str = include_str!("../../assets/runtime/Validators.luau");
const RUNTIME_TYPES: &str = include_str!("../../assets/runtime/Types.luau");
const RUNTIME_STATE: &str = include_str!("../../assets/runtime/State.luau");

/// Emits the bundled Luau runtime directly into `.rogrid/out/ReplicatedStorage/RoGrid/`.
pub fn emit_runtime(out_dir: &Path) -> Result<()> {
    let rogrid_dir = out_dir.join("ReplicatedStorage").join("RoGrid");
    fs::create_dir_all(&rogrid_dir)
        .with_context(|| format!("failed to create {}", rogrid_dir.display()))?;

    fs::write(rogrid_dir.join("init.luau"), RUNTIME_INIT)?;
    fs::write(rogrid_dir.join("Validators.luau"), RUNTIME_VALIDATORS)?;
    fs::write(rogrid_dir.join("Types.luau"), RUNTIME_TYPES)?;
    fs::write(rogrid_dir.join("State.luau"), RUNTIME_STATE)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn embedded_runtime_matches_workspace_runtime_sources() {
        let workspace_runtime = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("runtime")
            .join("src");
        if !workspace_runtime.exists() {
            // Running outside the git workspace (e.g. from a packaged crates.io tarball).
            return;
        }

        let norm = |s: &str| s.replace("\r\n", "\n");
        assert_eq!(
            norm(RUNTIME_INIT),
            norm(&fs::read_to_string(workspace_runtime.join("init.luau")).unwrap()),
            "crates/rogrid/assets/runtime/init.luau is out of sync with runtime/src/init.luau"
        );
        assert_eq!(
            norm(RUNTIME_VALIDATORS),
            norm(&fs::read_to_string(workspace_runtime.join("Validators.luau")).unwrap()),
            "crates/rogrid/assets/runtime/Validators.luau is out of sync with runtime/src/Validators.luau"
        );
        assert_eq!(
            norm(RUNTIME_TYPES),
            norm(&fs::read_to_string(workspace_runtime.join("Types.luau")).unwrap()),
            "crates/rogrid/assets/runtime/Types.luau is out of sync with runtime/src/Types.luau"
        );
        assert_eq!(
            norm(RUNTIME_STATE),
            norm(&fs::read_to_string(workspace_runtime.join("State.luau")).unwrap()),
            "crates/rogrid/assets/runtime/State.luau is out of sync with runtime/src/State.luau"
        );
    }
}
