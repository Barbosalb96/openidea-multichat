//! `gemfix watch`: observa os `.rs` do projeto e corrige a cada alteração.
//!
//! Sem dependência de notificação do sistema: compara, a cada segundo, uma
//! impressão digital (caminho, tamanho e data) dos arquivos. Nada é corrigido
//! enquanto você ainda está salvando: espera os arquivos assentarem.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::time::Duration;

/// Impressão digital dos `.rs` e dos `Cargo.toml`, sem `target`, `.git` e pastas ocultas.
pub fn fingerprint(root: &Path) -> u64 {
    let mut entries: Vec<(String, u64, u128)> = Vec::new();
    walk(root, root, &mut entries);
    entries.sort();
    let mut hasher = DefaultHasher::new();
    entries.hash(&mut hasher);
    hasher.finish()
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, u64, u128)>) {
    let Ok(read) = std::fs::read_dir(dir) else { return };
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(meta) = entry.metadata() else { continue };
        let path = entry.path();
        if meta.is_dir() {
            if name.starts_with('.') || name == "target" || name == "node_modules" {
                continue;
            }
            walk(root, &path, out);
        } else if name.ends_with(".rs") || name == "Cargo.toml" {
            let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().into_owned();
            out.push((rel, meta.len(), mtime));
        }
    }
}

/// Espera a próxima alteração e depois que ela assenta. `None` se `stop` disparou antes.
pub async fn wait_for_change(root: &Path, last: u64, settle: Duration, stop: impl std::future::Future<Output = ()>) -> Option<u64> {
    tokio::pin!(stop);
    loop {
        tokio::select! {
            () = &mut stop => return None,
            () = tokio::time::sleep(Duration::from_millis(500)) => {}
        }
        let now = fingerprint(root);
        if now == last {
            continue;
        }
        // Assentar: o mesmo valor por `settle` seguido.
        let mut stable = now;
        loop {
            tokio::time::sleep(settle).await;
            let again = fingerprint(root);
            if again == stable {
                return Some(again);
            }
            stable = again;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_changes_with_rs_files_but_not_with_target_or_other_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::write(root.join("src/a.rs"), "fn a() {}").unwrap();
        let base = fingerprint(root);

        std::fs::write(root.join("target/debug/x.rs"), "lixo").unwrap();
        std::fs::write(root.join("README.md"), "oi").unwrap();
        assert_eq!(fingerprint(root), base);

        std::fs::write(root.join("src/a.rs"), "fn a() { }").unwrap();
        assert_ne!(fingerprint(root), base);
        let after_edit = fingerprint(root);
        std::fs::write(root.join("src/b.rs"), "").unwrap();
        assert_ne!(fingerprint(root), after_edit);
    }

    #[tokio::test]
    async fn waits_for_a_change_and_for_it_to_settle() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "1").unwrap();
        let last = fingerprint(dir.path());
        let root = dir.path().to_path_buf();
        let writer = tokio::spawn({
            let root = root.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                std::fs::write(root.join("a.rs"), "22").unwrap();
                tokio::time::sleep(Duration::from_millis(100)).await;
                std::fs::write(root.join("a.rs"), "333").unwrap(); // ainda salvando
            }
        });
        let got = wait_for_change(&root, last, Duration::from_millis(250), std::future::pending()).await.unwrap();
        writer.await.unwrap();
        assert_eq!(got, fingerprint(&root), "só devolve depois de assentar");
        assert_ne!(got, last);
    }

    #[tokio::test]
    async fn stop_ends_the_wait() {
        let dir = tempfile::tempdir().unwrap();
        let last = fingerprint(dir.path());
        let r = wait_for_change(dir.path(), last, Duration::from_millis(50), tokio::time::sleep(Duration::from_millis(100))).await;
        assert_eq!(r, None);
    }
}
