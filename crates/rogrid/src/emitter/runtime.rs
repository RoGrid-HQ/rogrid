use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

const RUNTIME_INIT: &str = include_str!("../../../../runtime/src/init.luau");
const RUNTIME_VALIDATORS: &str = include_str!("../../../../runtime/src/Validators.luau");
const RUNTIME_TYPES: &str = include_str!("../../../../runtime/src/Types.luau");

/// Emits the bundled Luau runtime directly into `.rogrid/out/ReplicatedStorage/RoGrid/`.
pub fn emit_runtime(out_dir: &Path) -> Result<()> {
    let rogrid_dir = out_dir.join("ReplicatedStorage").join("RoGrid");
    fs::create_dir_all(&rogrid_dir)
        .with_context(|| format!("failed to create {}", rogrid_dir.display()))?;

    fs::write(rogrid_dir.join("init.luau"), RUNTIME_INIT)?;
    fs::write(rogrid_dir.join("Validators.luau"), RUNTIME_VALIDATORS)?;
    fs::write(rogrid_dir.join("Types.luau"), RUNTIME_TYPES)?;
    Ok(())
}
