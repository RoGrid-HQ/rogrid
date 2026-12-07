use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

use crate::assets;
use crate::emitter::EmitMode;

/// Emits the bundled Luau runtime directly into `<out_dir>/ReplicatedStorage/RoGrid/`.
/// In `EmitMode::Dev`, also emits the server-only dev inspector module into
/// `<out_dir>/ServerScriptService/RoGridInspector.luau` (never under `ReplicatedStorage`).
pub fn emit_runtime(out_dir: &Path, mode: EmitMode) -> Result<()> {
    let rogrid_dir = out_dir.join("ReplicatedStorage").join("RoGrid");
    fs::create_dir_all(&rogrid_dir)
        .with_context(|| format!("failed to create {}", rogrid_dir.display()))?;

    let files = [
        ("init.luau", assets::RUNTIME_INIT),
        ("Validators.luau", assets::RUNTIME_VALIDATORS),
        ("Types.luau", assets::RUNTIME_TYPES),
        ("State.luau", assets::RUNTIME_STATE),
        ("Codec.luau", assets::RUNTIME_CODEC),
    ];

    for (name, embedded) in files {
        let content = assets::runtime_source(name, embedded);
        fs::write(rogrid_dir.join(name), content.as_ref())?;
    }

    if mode == EmitMode::Dev {
        let server_dir = out_dir.join("ServerScriptService");
        fs::create_dir_all(&server_dir)
            .with_context(|| format!("failed to create {}", server_dir.display()))?;
        let inspector_src = assets::runtime_source("Inspector.luau", assets::RUNTIME_INSPECTOR);
        fs::write(
            server_dir.join("RoGridInspector.luau"),
            inspector_src.as_ref(),
        )?;
    }

    Ok(())
}
