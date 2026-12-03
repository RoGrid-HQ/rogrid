use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

use crate::assets;

/// Emits the bundled Luau runtime directly into `.rogrid/out/ReplicatedStorage/RoGrid/`.
pub fn emit_runtime(out_dir: &Path) -> Result<()> {
    let rogrid_dir = out_dir.join("ReplicatedStorage").join("RoGrid");
    fs::create_dir_all(&rogrid_dir)
        .with_context(|| format!("failed to create {}", rogrid_dir.display()))?;

    let files = [
        ("init.luau", assets::RUNTIME_INIT),
        ("Validators.luau", assets::RUNTIME_VALIDATORS),
        ("Types.luau", assets::RUNTIME_TYPES),
        ("State.luau", assets::RUNTIME_STATE),
    ];

    for (name, embedded) in files {
        let content = assets::runtime_source(name, embedded);
        fs::write(rogrid_dir.join(name), content.as_ref())?;
    }
    Ok(())
}
