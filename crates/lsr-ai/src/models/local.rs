//! Models outside the catalogue: a path (or an unknown ID) a project names.
//!
//! Such a model has no licence record and no pinned hash, so the engine
//! accepts it only in formats that cannot run code when they are loaded:
//!
//! - a `.safetensors` or `.onnx` file;
//! - a folder (a diffusers model, an ONNX model folder) whose weights are
//!   safetensors. It is read two levels deep (the folder and its component
//!   folders such as `unet/`). A pickle-format weight file (`.ckpt`, `.pt`,
//!   `.pth`, `.pkl`, `.pickle`) refuses it; a `.bin` is allowed only beside
//!   a `.safetensors` file, because the hosts then load the safetensors one.
//!   Two files that would lead a loader elsewhere refuse it too: a
//!   safetensors shard index naming anything but `.safetensors` files of its
//!   own folder, and an `adapter_config.json`, which names another model.
//!   Config, tokenizer and other files are not weights and are allowed.
//!
//! This scan is a courtesy check that gives an early, clear error; the
//! enforcement is the AI Host, whose adapters load safetensors only
//! (`use_safetensors=True`, and only from their own disk). The scan does
//! not see everything, and that is safe only because of the host:
//!
//! - a linked subfolder is not followed (a link is judged by its name, like
//!   a file), and nothing deeper than two levels is read;
//! - a path that does not exist here passes: it may name a file on a LAN or
//!   cloud host, which refuses pickle formats itself.
//!
//! A folder with more than [`MAX_ENTRIES`] entries is refused rather than
//! passed half-read, so "accepted" always means every entry in reach was
//! looked at. This reads the disk, so call it off the render thread.

use std::path::Path;

/// File extensions of pickle-format weights (loading one can run code).
pub const PICKLE_EXTENSIONS: &[&str] = &["ckpt", "pt", "pth", "bin", "pkl", "pickle"];

/// Loose files accepted as a model.
const MODEL_FILES: &[&str] = &["safetensors", "onnx"];

/// Folder levels read: the model folder and its component folders.
const MAX_DEPTH: usize = 2;

/// Entries read before the folder is refused as too large to check (a
/// model folder has a few dozen).
const MAX_ENTRIES: usize = 4096;

fn extension(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

fn is_pickle(path: &Path) -> bool {
    PICKLE_EXTENSIONS.contains(&extension(path).as_str())
}

fn pickle_refusal(file: &Path) -> String {
    format!(
        "{} is a pickle-format weight file, which can run code when it is loaded. A model \
         from outside the model manager must be safetensors: convert it to .safetensors \
         (for example with the `safetensors` package), or pick a model in the model manager",
        file.display()
    )
}

/// Whether the model at `path` may be sent to an AI host. `Err` says why
/// not and what to do.
pub fn check_local_model(path: &Path) -> Result<(), String> {
    let Ok(meta) = std::fs::metadata(path) else {
        return Ok(());
    };
    if meta.is_dir() {
        let mut seen = 0;
        return check_folder(path, 0, &mut seen);
    }
    if MODEL_FILES.contains(&extension(path).as_str()) {
        Ok(())
    } else if is_pickle(path) {
        Err(pickle_refusal(path))
    } else {
        Err(format!(
            "{} is not a .safetensors or .onnx file or a model folder; a model from outside \
             the model manager must be one of those",
            path.display()
        ))
    }
}

/// A shard index (`<weights>.safetensors.index.json`, or with a variant's
/// name before `.json`) may name only `.safetensors` files of its folder:
/// the loaders open whatever it names.
fn check_shard_index(index: &Path) -> Result<(), String> {
    let unreadable = |e: &dyn std::fmt::Display| format!("{}: {e}", index.display());
    let text = std::fs::read(index).map_err(|e| unreadable(&e))?;
    let json: serde_json::Value = serde_json::from_slice(&text).map_err(|e| unreadable(&e))?;
    let map = json["weight_map"]
        .as_object()
        .ok_or_else(|| unreadable(&"not a shard index (no `weight_map`)"))?;
    for shard in map.values() {
        let name = shard.as_str().unwrap_or_default();
        if name.contains(['/', '\\']) || extension(Path::new(name)) != "safetensors" {
            return Err(format!(
                "{} names {shard}, which is not a .safetensors file of its folder",
                index.display()
            ));
        }
    }
    Ok(())
}

fn check_folder(dir: &Path, depth: usize, seen: &mut usize) -> Result<(), String> {
    let err = |e: std::io::Error| format!("{}: {e}", dir.display());
    let mut has_safetensors = false;
    let mut bins = Vec::new();
    let mut subdirs = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(err)? {
        let entry = entry.map_err(err)?;
        *seen += 1;
        if *seen > MAX_ENTRIES {
            return Err(format!(
                "{} holds more than {MAX_ENTRIES} files; point the node at the model folder itself",
                dir.display()
            ));
        }
        let path = entry.path();
        // Not followed: a link is judged by its name like a file.
        let ty = entry.file_type().map_err(err)?;
        if ty.is_dir() {
            subdirs.push(path);
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name == "adapter_config.json" {
            return Err(format!(
                "{} would load another model in this one's place: remove it, or use the adapter \
                 as a LoRA",
                path.display()
            ));
        }
        if name.contains(".safetensors.index.") {
            check_shard_index(&path)?;
        }
        match extension(&path).as_str() {
            "safetensors" => has_safetensors = true,
            "bin" => bins.push(path),
            _ if is_pickle(&path) => return Err(pickle_refusal(&path)),
            _ => {}
        }
    }
    if !has_safetensors && let Some(bin) = bins.first() {
        return Err(pickle_refusal(bin));
    }
    if depth + 1 < MAX_DEPTH {
        subdirs.sort();
        for sub in subdirs {
            check_folder(&sub, depth + 1, seen)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("lsr-local-model-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn pickle_files_and_folders_are_refused_with_the_file_named() {
        let dir = temp("refuse");
        for name in ["model.ckpt", "model.bin", "model.PT", "weights.pth"] {
            let f = dir.join(name);
            std::fs::write(&f, b"not really a pickle").unwrap();
            let e = check_local_model(&f).unwrap_err();
            assert!(e.contains(name) && e.contains("safetensors"), "{e}");
        }
        // A diffusers folder whose UNet is pickle only.
        let model = dir.join("sd");
        std::fs::create_dir_all(model.join("unet")).unwrap();
        std::fs::write(model.join("model_index.json"), b"{}").unwrap();
        std::fs::write(model.join("unet/diffusion_pytorch_model.bin"), b"x").unwrap();
        let e = check_local_model(&model).unwrap_err();
        assert!(e.contains("diffusion_pytorch_model.bin"), "{e}");
        // A .bin beside a .safetensors is ignored by the host: allowed.
        std::fs::write(model.join("unet/diffusion_pytorch_model.safetensors"), b"x").unwrap();
        assert_eq!(check_local_model(&model), Ok(()));
        // A .ckpt anywhere in it is not.
        std::fs::write(model.join("extra.ckpt"), b"x").unwrap();
        assert!(
            check_local_model(&model)
                .unwrap_err()
                .contains("extra.ckpt")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_that_lead_elsewhere_are_refused() {
        let dir = temp("elsewhere");
        let unet = dir.join("unet");
        std::fs::create_dir_all(&unet).unwrap();
        std::fs::write(unet.join("a.safetensors"), b"x").unwrap();
        for index in ["m.safetensors.index.json", "m.safetensors.index.fp16.json"] {
            let index = unet.join(index);
            let write = |shard: &str| {
                let map = serde_json::json!({"weight_map": {"k": "a.safetensors", "l": shard}});
                std::fs::write(&index, map.to_string()).unwrap();
            };
            write("b.safetensors");
            assert_eq!(check_local_model(&dir), Ok(()));
            for shard in ["evil.bin", "../b.safetensors", ""] {
                write(shard);
                let e = check_local_model(&dir).unwrap_err();
                assert!(e.contains(&format!("{shard:?}")), "{e}");
            }
            std::fs::write(&index, b"{}").unwrap();
            assert!(check_local_model(&dir).is_err());
            std::fs::remove_file(&index).unwrap();
        }
        std::fs::write(unet.join("adapter_config.json"), b"{}").unwrap();
        let e = check_local_model(&dir).unwrap_err();
        assert!(e.contains("adapter_config.json"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn safetensors_onnx_and_absent_paths_pass() {
        let dir = temp("pass");
        for name in ["a.safetensors", "b.onnx"] {
            std::fs::write(dir.join(name), b"x").unwrap();
            assert_eq!(check_local_model(&dir.join(name)), Ok(()));
        }
        std::fs::write(dir.join("c.gguf"), b"x").unwrap();
        assert!(check_local_model(&dir.join("c.gguf")).is_err());
        std::fs::remove_file(dir.join("c.gguf")).unwrap();
        assert_eq!(check_local_model(&dir), Ok(()));
        // Not on this machine: the host decides (and refuses pickle itself).
        assert_eq!(check_local_model(&dir.join("elsewhere/model.ckpt")), Ok(()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
