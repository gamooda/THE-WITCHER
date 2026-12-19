use embed_manifest::{embed_manifest, manifest::ExecutionLevel, new_manifest};

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_manifest(
            new_manifest("com.gamooda.witcherprofiler")
                .requested_execution_level(ExecutionLevel::RequireAdministrator),
        )
        .expect("Не удалось встроить manifest с правами администратора");
    }
    tauri_build::build()
}
