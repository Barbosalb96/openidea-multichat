//! Passo 6 do agente: transformar os blocos da resposta em alterações.
//!
//! Cada bloco substitui só o seu item, localizado pelo intervalo do recorte
//! ou pelo nome. O código novo é validado com `syn` (como item e, depois, o
//! arquivo inteiro) e recebe a indentação, os doc comments e o fim de linha
//! do original quando a IA os esquece. O resultado é um [`ChangeSet`] com o
//! diff de cada arquivo.
//!
//! - Modo CLI: [`write_changes`] grava no disco, com backup, e devolve um
//!   [`Backup`] que sabe desfazer.
//! - Modo IDE: nada é gravado; o plugin recebe o `ChangeSet` e aplica pelo editor.

use std::fmt;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use similar::TextDiff;

use crate::response::FileBlock;
use crate::safety::{self, SafetyError};
use crate::slice::{self, NamedItem, Slice, SliceKind};

/// Um item trocado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ItemChange {
    pub item: String,
    /// Bytes do item no arquivo original.
    pub byte_range: Range<usize>,
    pub old_code: String,
    pub new_code: String,
}

/// Todas as trocas de um arquivo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileChange {
    /// Relativo à raiz do projeto.
    pub path: PathBuf,
    pub old_source: String,
    pub new_source: String,
    /// Diff unificado (`a/caminho` → `b/caminho`).
    pub diff: String,
    pub items: Vec<ItemChange>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ChangeSet {
    pub files: Vec<FileChange>,
}

impl ChangeSet {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Os diffs de todos os arquivos, juntos.
    pub fn diff(&self) -> String {
        self.files.iter().map(|f| f.diff.as_str()).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyError {
    Unsafe(SafetyError),
    Read { path: String, reason: String },
    UnknownItem { path: String, item: String },
    AmbiguousItem { path: String, item: String, count: usize },
    InvalidItem { item: String, reason: String },
    InvalidFile { path: String, reason: String },
    Overlap { path: String },
}

impl fmt::Display for ApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsafe(e) => write!(f, "{e}"),
            Self::Read { path, reason } => write!(f, "não consegui ler {path}: {reason}"),
            Self::UnknownItem { path, item } => write!(f, "item {item} não encontrado em {path}"),
            Self::AmbiguousItem { path, item, count } => write!(f, "{count} itens chamados {item} em {path}"),
            Self::InvalidItem { item, reason } => write!(f, "o código devolvido para {item} não é Rust válido: {reason}"),
            Self::InvalidFile { path, reason } => write!(f, "{path} deixaria de ser Rust válido: {reason}"),
            Self::Overlap { path } => write!(f, "dois blocos alteram o mesmo trecho de {path}"),
        }
    }
}

impl std::error::Error for ApplyError {}

/// Planeja as alterações dos `blocks` a partir dos arquivos atuais em `root`.
/// Nada é gravado.
pub fn plan_changes(root: &Path, slice: &Slice, blocks: &[FileBlock]) -> Result<ChangeSet, ApplyError> {
    let mut groups: Vec<(PathBuf, Vec<&FileBlock>)> = Vec::new();
    for block in blocks {
        let rel = safety::clean_relative(&block.path).map_err(ApplyError::Unsafe)?;
        match groups.iter_mut().find(|(p, _)| *p == rel) {
            Some((_, list)) => list.push(block),
            None => groups.push((rel, vec![block])),
        }
    }

    let slice_file = safety::clean_relative(&slice.file.to_string_lossy()).ok();
    let mut out = ChangeSet::default();
    for (rel, blocks) in groups {
        let abs = safety::resolve_writable(root, &rel).map_err(ApplyError::Unsafe)?;
        let source = fs::read_to_string(&abs)
            .map_err(|e| ApplyError::Read { path: rel.display().to_string(), reason: e.to_string() })?;
        let own_slice = (slice_file.as_deref() == Some(rel.as_path())).then_some(slice);
        if let Some(change) = plan_file(&rel, &source, &blocks, own_slice)? {
            out.files.push(change);
        }
    }
    Ok(out)
}

/// Planeja as alterações de um arquivo já lido. `slice` é o recorte enviado,
/// se ele for deste arquivo. `None` quando nada muda.
pub fn plan_file(
    rel: &Path,
    source: &str,
    blocks: &[&FileBlock],
    slice: Option<&Slice>,
) -> Result<Option<FileChange>, ApplyError> {
    let path = rel.display().to_string().replace('\\', "/");
    let named = slice::named_items(source);
    // O recorte só vale se o arquivo ainda tem aquele código naquele lugar.
    let slice = slice.filter(|s| source.get(s.byte_range.clone()) == Some(s.code.as_str()));

    let mut edits: Vec<ItemChange> = Vec::new();
    for block in blocks {
        let range = resolve_range(&path, block, named.as_deref(), slice, blocks.len())?;
        let old = &source[range.clone()];
        let new_code = adapt(old, &block.code);
        let is_window = slice.is_some_and(|s| s.kind == SliceKind::Window && s.byte_range == range);
        if !is_window {
            validate_item(&block.item, &new_code)?;
        }
        if new_code != old {
            edits.push(ItemChange {
                item: block.item.clone(),
                byte_range: range,
                old_code: old.to_string(),
                new_code,
            });
        }
    }
    if edits.is_empty() {
        return Ok(None);
    }

    edits.sort_by_key(|e| e.byte_range.start);
    if edits.windows(2).any(|w| w[0].byte_range.end > w[1].byte_range.start) {
        return Err(ApplyError::Overlap { path });
    }
    let mut new_source = source.to_string();
    for e in edits.iter().rev() {
        new_source.replace_range(e.byte_range.clone(), &e.new_code);
    }

    // Se o arquivo era válido, tem de continuar válido.
    if named.is_some() {
        let parsed = syn::parse_file(&new_source).map(|_| ()).map_err(|e| e.to_string());
        proc_macro2::extra::invalidate_current_thread_spans();
        if let Err(reason) = parsed {
            return Err(ApplyError::InvalidFile { path, reason });
        }
    }

    let diff = TextDiff::from_lines(source, &new_source)
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{path}"), &format!("b/{path}"))
        .to_string();
    Ok(Some(FileChange {
        path: rel.to_path_buf(),
        old_source: source.to_string(),
        new_source,
        diff,
        items: edits,
    }))
}

/// Onde o bloco entra: o recorte enviado (mesmo nome), um item com esse nome
/// no arquivo, ou, se este é o único bloco do arquivo do recorte, o próprio
/// recorte (o markdown do Gemini às vezes come `<Tipo as Trait>` do nome).
fn resolve_range(
    path: &str,
    block: &FileBlock,
    named: Option<&[NamedItem]>,
    slice: Option<&Slice>,
    blocks_in_file: usize,
) -> Result<Range<usize>, ApplyError> {
    if let Some(s) = slice.filter(|s| same_name(&s.item_name, &block.item)) {
        return Ok(s.byte_range.clone());
    }
    if let Some(named) = named {
        let hits: Vec<&NamedItem> = named.iter().filter(|n| same_name(&n.name, &block.item)).collect();
        match hits.len() {
            0 => {}
            1 => return Ok(hits[0].byte_range.clone()),
            count => {
                return Err(ApplyError::AmbiguousItem { path: path.into(), item: block.item.clone(), count })
            }
        }
    }
    if let Some(s) = slice.filter(|_| blocks_in_file == 1) {
        return Ok(s.byte_range.clone());
    }
    Err(ApplyError::UnknownItem { path: path.into(), item: block.item.clone() })
}

fn same_name(a: &str, b: &str) -> bool {
    a.split_whitespace().eq(b.split_whitespace())
}

fn validate_item(item: &str, code: &str) -> Result<(), ApplyError> {
    let result = match syn::parse_str::<syn::Item>(code) {
        Ok(_) => Ok(()),
        Err(e) => {
            if syn::parse_str::<syn::ImplItem>(code).is_ok() || syn::parse_str::<syn::TraitItem>(code).is_ok() {
                Ok(())
            } else {
                Err(ApplyError::InvalidItem { item: item.into(), reason: e.to_string() })
            }
        }
    };
    proc_macro2::extra::invalidate_current_thread_spans();
    result
}

/// Ajusta o código da IA ao original: indentação (método devolvido sem os 4
/// espaços), doc comments e atributos esquecidos, e fim de linha CRLF.
fn adapt(old: &str, new: &str) -> String {
    let mut new = new.replace("\r\n", "\n");

    let first_line = |s: &str| s.lines().find(|l| !l.trim().is_empty()).map(str::to_string);
    let indent_of = |l: &str| l[..l.len() - l.trim_start().len()].to_string();
    let old_indent = first_line(old).map(|l| indent_of(&l)).unwrap_or_default();
    let new_indent = first_line(&new).map(|l| indent_of(&l)).unwrap_or_default();
    if !old_indent.is_empty() && new_indent.is_empty() {
        new = new
            .lines()
            .map(|l| if l.trim().is_empty() { l.to_string() } else { format!("{old_indent}{l}") })
            .collect::<Vec<_>>()
            .join("\n");
    }

    let attrs = attr_prefix(old);
    let new_has_attrs = first_line(&new).is_some_and(|l| is_attr_line(&l));
    if !attrs.is_empty() && !new_has_attrs {
        new = format!("{attrs}\n{new}");
    }

    if old.contains("\r\n") {
        new = new.replace('\n', "\r\n");
    }
    new
}

fn is_attr_line(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("#[") || t.starts_with("///") || t.starts_with("//!")
}

/// Linhas de atributos e doc comments no começo do item, incluindo atributos
/// em várias linhas (`#[derive(\n  Debug,\n)]`).
fn attr_prefix(code: &str) -> String {
    let code = code.replace("\r\n", "\n");
    let mut out = Vec::new();
    let mut depth: i64 = 0;
    for line in code.lines() {
        if depth == 0 && !is_attr_line(line) {
            break;
        }
        if !line.trim_start().starts_with("//") {
            depth += line.matches('[').count() as i64 - line.matches(']').count() as i64;
            depth = depth.max(0);
        }
        out.push(line);
    }
    out.join("\n")
}

// ---------------------------------------------------------------------------
// Disco (modo CLI)

/// Cópia do que havia antes de gravar, para desfazer.
#[derive(Debug)]
pub struct Backup {
    /// `<raiz>/target/gemfix-backup/<id>/`, com os arquivos originais.
    pub dir: PathBuf,
    entries: Vec<BackupEntry>,
}

#[derive(Debug)]
struct BackupEntry {
    abs: PathBuf,
    rel: PathBuf,
    old: String,
    written: String,
}

/// Grava as alterações. Antes confere que cada arquivo ainda está como no
/// plano e guarda uma cópia em `target/gemfix-backup/`. Se uma gravação
/// falha, as anteriores são desfeitas.
pub fn write_changes(root: &Path, changes: &ChangeSet) -> Result<Backup> {
    let mut targets = Vec::new();
    for fc in &changes.files {
        let abs = safety::resolve_writable(root, &fc.path)?;
        let current = fs::read_to_string(&abs).with_context(|| format!("lendo {}", fc.path.display()))?;
        if current != fc.old_source {
            bail!("{} mudou depois da proposta; peça a correção de novo", fc.path.display());
        }
        targets.push((abs, fc));
    }

    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let dir = root.join("target").join("gemfix-backup").join(format!("{stamp}-{}", std::process::id()));
    for (_, fc) in &targets {
        let copy = dir.join(&fc.path);
        if let Some(parent) = copy.parent() {
            fs::create_dir_all(parent).with_context(|| format!("criando {}", parent.display()))?;
        }
        fs::write(&copy, &fc.old_source).with_context(|| format!("backup de {}", fc.path.display()))?;
    }

    let mut backup = Backup { dir, entries: Vec::new() };
    for (abs, fc) in targets {
        if let Err(e) = write_atomic(&abs, &fc.new_source) {
            let _ = backup.restore();
            return Err(e.context(format!("gravando {}", fc.path.display())));
        }
        backup.entries.push(BackupEntry {
            abs,
            rel: fc.path.clone(),
            old: fc.old_source.clone(),
            written: fc.new_source.clone(),
        });
    }
    Ok(backup)
}

impl Backup {
    /// Volta cada arquivo ao conteúdo de antes. Um arquivo que alguém editou
    /// depois da gravação não é tocado (a cópia continua em `dir`).
    pub fn restore(&self) -> Result<()> {
        let mut problems = Vec::new();
        for e in self.entries.iter().rev() {
            match fs::read_to_string(&e.abs) {
                Ok(cur) if cur == e.written => write_atomic(&e.abs, &e.old)?,
                Ok(cur) if cur == e.old => {}
                Ok(_) => problems.push(format!(
                    "{} foi editado depois da alteração; a versão anterior está em {}",
                    e.rel.display(),
                    self.dir.join(&e.rel).display()
                )),
                Err(err) => problems.push(format!("{}: {err}", e.rel.display())),
            }
        }
        if !problems.is_empty() {
            bail!("não consegui desfazer tudo:\n{}", problems.join("\n"));
        }
        Ok(())
    }
}

/// Grava em um arquivo temporário ao lado e renomeia, mantendo as permissões.
fn write_atomic(abs: &Path, text: &str) -> Result<()> {
    let tmp = abs.with_extension("rs.gemfix-tmp");
    fs::write(&tmp, text)?;
    if let Ok(meta) = fs::metadata(abs) {
        let _ = fs::set_permissions(&tmp, meta.permissions());
    }
    fs::rename(&tmp, abs)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Aprovação

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApprovalMode {
    /// Só mostra o diff.
    DryRun,
    /// Pergunta antes de aplicar.
    #[default]
    Confirm,
    /// Aplica sozinho, mas só em arquivos da allowlist; fora dela, pergunta.
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    ShowOnly,
    Ask,
    Apply,
}

/// `auto_allowlist`: pastas ou arquivos (relativos à raiz) que o modo auto
/// pode alterar sem perguntar, como `src`.
pub fn decide(mode: ApprovalMode, changes: &ChangeSet, auto_allowlist: &[PathBuf]) -> Decision {
    match mode {
        ApprovalMode::DryRun => Decision::ShowOnly,
        ApprovalMode::Confirm => Decision::Ask,
        ApprovalMode::Auto => {
            let allowed = changes
                .files
                .iter()
                .all(|f| auto_allowlist.iter().any(|a| f.path.starts_with(a)));
            if allowed { Decision::Apply } else { Decision::Ask }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slice::{slice_source, SignatureIndex, SliceOptions};

    const SRC: &str = "use std::fmt;\n\npub struct C {\n    pub v: u32,\n}\n\nimpl C {\n    /// Soma um.\n    #[inline]\n    pub fn inc(&mut self) {\n        self.v += \"1\";\n    }\n\n    pub fn get(&self) -> u32 {\n        self.v\n    }\n}\n\nimpl fmt::Display for C {\n    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {\n        write!(f, \"{}\", self.v)\n    }\n}\n\nfn main() {}\n";

    fn slice_at(src: &str, needle: &str) -> Slice {
        let line = src.lines().position(|l| l.contains(needle)).unwrap() + 1;
        slice_source(Path::new("src/main.rs"), src, line, &[], &SignatureIndex::default(), &SliceOptions::default())
    }

    fn block(item: &str, code: &str) -> FileBlock {
        FileBlock { path: "src/main.rs".into(), item: item.into(), code: code.into() }
    }

    fn plan(src: &str, slice: Option<&Slice>, blocks: &[FileBlock]) -> Result<Option<FileChange>, ApplyError> {
        let refs: Vec<&FileBlock> = blocks.iter().collect();
        plan_file(Path::new("src/main.rs"), src, &refs, slice)
    }

    #[test]
    fn replaces_only_the_item_and_restores_indent_and_docs() {
        let s = slice_at(SRC, "self.v += ");
        assert_eq!(s.item_name, "C::inc");
        let fix = block("C::inc", "pub fn inc(&mut self) {\n    self.v += 1;\n}");
        let fc = plan(SRC, Some(&s), &[fix]).unwrap().unwrap();
        let want = SRC.replace("self.v += \"1\";", "self.v += 1;");
        assert_eq!(fc.new_source, want);
        assert_eq!(fc.items[0].item, "C::inc");
        assert!(fc.diff.contains("--- a/src/main.rs\n+++ b/src/main.rs\n"), "{}", fc.diff);
        assert!(fc.diff.contains("-        self.v += \"1\";\n+        self.v += 1;\n"));
    }

    #[test]
    fn locates_other_items_by_name_and_applies_several() {
        let s = slice_at(SRC, "self.v += ");
        let blocks = [
            block("C::get", "    pub fn get(&self) -> u32 {\n        self.v + 0\n    }"),
            block("C::inc", "    pub fn inc(&mut self) {\n        self.v += 1;\n    }"),
            block("main", "fn main() {\n    println!(\"oi\");\n}"),
        ];
        let fc = plan(SRC, Some(&s), &blocks).unwrap().unwrap();
        assert_eq!(fc.items.len(), 3);
        assert!(fc.new_source.contains("self.v + 0"));
        assert!(fc.new_source.contains("/// Soma um.\n    #[inline]\n    pub fn inc(&mut self) {\n        self.v += 1;"));
        assert!(fc.new_source.contains("println!(\"oi\")"));
    }

    #[test]
    fn mangled_name_falls_back_to_slice_when_single_block() {
        let s = slice_at(SRC, "write!(f");
        assert_eq!(s.item_name, "<C as Display>::fmt");
        let code = "fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {\n    write!(f, \"[{}]\", self.v)\n}";
        let fc = plan(SRC, Some(&s), &[block("::fmt", code)]).unwrap().unwrap();
        assert!(fc.new_source.contains("        write!(f, \"[{}]\", self.v)\n    }\n}"));

        // Com dois blocos o palpite não é feito.
        let two = [block("::fmt", code), block("main", "fn main() {}")];
        assert!(matches!(plan(SRC, Some(&s), &two), Err(ApplyError::UnknownItem { .. })));
    }

    #[test]
    fn rejects_invalid_code_and_unknown_or_ambiguous_items() {
        let s = slice_at(SRC, "self.v += ");
        assert!(matches!(
            plan(SRC, Some(&s), &[block("C::inc", "pub fn inc(&mut self) { self.v += ")]),
            Err(ApplyError::InvalidItem { .. })
        ));
        assert!(matches!(
            plan(SRC, None, &[block("nao_existe", "fn nao_existe() {}")]),
            Err(ApplyError::UnknownItem { .. })
        ));
        let dup = "struct A;\nimpl A {\n    fn a() {}\n}\nimpl A {\n    fn b() {}\n}\n";
        assert!(matches!(
            plan(dup, None, &[block("impl A", "impl A {}")]),
            Err(ApplyError::AmbiguousItem { count: 2, .. })
        ));
    }

    #[test]
    fn rejects_item_that_breaks_the_file() {
        // Um item válido sozinho, mas um `impl` dentro de um bloco `impl` não é.
        let s = slice_at(SRC, "self.v += ");
        let r = plan(SRC, Some(&s), &[block("C::inc", "impl C { fn inc(&mut self) {} }")]);
        assert!(matches!(r, Err(ApplyError::InvalidFile { .. })), "{r:?}");
    }

    #[test]
    fn overlapping_blocks_are_rejected() {
        let s = slice_at(SRC, "self.v += ");
        let blocks = [block("impl C", "impl C {}"), block("C::get", "fn get(&self) -> u32 { 0 }")];
        assert!(matches!(plan(SRC, Some(&s), &blocks), Err(ApplyError::Overlap { .. })));
    }

    #[test]
    fn unchanged_code_is_no_change() {
        let s = slice_at(SRC, "fn main");
        assert_eq!(plan(SRC, Some(&s), &[block("main", "fn main() {}")]).unwrap(), None);
    }

    #[test]
    fn window_slice_is_replaced_as_lines() {
        let broken = "fn a() {\n    let x = ;\n}\n";
        let s = slice_source(Path::new("src/main.rs"), broken, 2, &[], &SignatureIndex::default(), &SliceOptions::default());
        assert_eq!(s.item_name, "lines:1-3");
        let fc = plan(broken, Some(&s), &[block("lines:1-3", "fn a() {\n    let x = 1;\n}")]).unwrap().unwrap();
        assert_eq!(fc.new_source, "fn a() {\n    let x = 1;\n}\n");
    }

    #[test]
    fn keeps_crlf() {
        let src = "fn a() -> u8 {\r\n    \"x\"\r\n}\r\n";
        let s = slice_source(Path::new("src/main.rs"), src, 2, &[], &SignatureIndex::default(), &SliceOptions::default());
        let fc = plan(src, Some(&s), &[block("a", "fn a() -> u8 {\n    1\n}")]).unwrap().unwrap();
        assert_eq!(fc.new_source, "fn a() -> u8 {\r\n    1\r\n}\r\n");
    }

    #[test]
    fn multiline_attribute_prefix() {
        assert_eq!(attr_prefix("#[derive(\n    Debug,\n)]\nstruct A;"), "#[derive(\n    Debug,\n)]");
        assert_eq!(attr_prefix("/// doc [x]\nfn a() {}"), "/// doc [x]");
        assert_eq!(attr_prefix("fn a() {}"), "");
    }

    fn project(src: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/main.rs"), src).unwrap();
        dir
    }

    #[test]
    fn plan_changes_reads_disk_and_refuses_unsafe_paths() {
        let dir = project(SRC);
        let s = slice_at(SRC, "self.v += ");
        let cs = plan_changes(dir.path(), &s, &[block("C::inc", "fn inc(&mut self) { self.v += 1; }")]).unwrap();
        assert_eq!(cs.files.len(), 1);

        let evil = FileBlock { path: "../fora.rs".into(), item: "f".into(), code: "fn f() {}".into() };
        assert!(matches!(plan_changes(dir.path(), &s, &[evil]), Err(ApplyError::Unsafe(_))));
        let env = FileBlock { path: ".env".into(), item: "f".into(), code: "x".into() };
        assert!(matches!(plan_changes(dir.path(), &s, &[env]), Err(ApplyError::Unsafe(_))));
    }

    #[test]
    fn write_backup_and_restore() {
        let dir = project(SRC);
        let file = dir.path().join("src/main.rs");
        let s = slice_at(SRC, "self.v += ");
        let cs = plan_changes(dir.path(), &s, &[block("C::inc", "fn inc(&mut self) { self.v += 1; }")]).unwrap();

        let backup = write_changes(dir.path(), &cs).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), cs.files[0].new_source);
        assert_eq!(fs::read_to_string(backup.dir.join("src/main.rs")).unwrap(), SRC);
        assert!(backup.dir.starts_with(dir.path().join("target/gemfix-backup")));

        backup.restore().unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), SRC);
        backup.restore().unwrap(); // idempotente
    }

    #[test]
    fn write_refuses_stale_plan_and_restore_keeps_user_edits() {
        let dir = project(SRC);
        let file = dir.path().join("src/main.rs");
        let s = slice_at(SRC, "self.v += ");
        let cs = plan_changes(dir.path(), &s, &[block("C::inc", "fn inc(&mut self) { self.v += 1; }")]).unwrap();

        fs::write(&file, format!("{SRC}// editado\n")).unwrap();
        assert!(write_changes(dir.path(), &cs).unwrap_err().to_string().contains("mudou depois"));

        fs::write(&file, SRC).unwrap();
        let backup = write_changes(dir.path(), &cs).unwrap();
        fs::write(&file, "// o usuário mexeu\n").unwrap();
        let err = backup.restore().unwrap_err().to_string();
        assert!(err.contains("foi editado depois"), "{err}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "// o usuário mexeu\n");
    }

    #[test]
    fn approval_modes() {
        let fc = |p: &str| FileChange {
            path: p.into(),
            old_source: String::new(),
            new_source: String::new(),
            diff: String::new(),
            items: vec![],
        };
        let inside = ChangeSet { files: vec![fc("src/a.rs")] };
        let outside = ChangeSet { files: vec![fc("src/a.rs"), fc("build.rs")] };
        let allow = [PathBuf::from("src")];
        assert_eq!(decide(ApprovalMode::DryRun, &inside, &allow), Decision::ShowOnly);
        assert_eq!(decide(ApprovalMode::Confirm, &inside, &allow), Decision::Ask);
        assert_eq!(decide(ApprovalMode::Auto, &inside, &allow), Decision::Apply);
        assert_eq!(decide(ApprovalMode::Auto, &outside, &allow), Decision::Ask);
        assert_eq!(decide(ApprovalMode::Auto, &ChangeSet { files: vec![fc("srcx/a.rs")] }, &allow), Decision::Ask);
    }
}
