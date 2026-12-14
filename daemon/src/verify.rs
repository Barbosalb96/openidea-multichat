//! Passo 7 do agente: rodar o `cargo check` de novo e decidir se a alteração fica.
//!
//! | depois da alteração                          | veredito    | fica? |
//! |----------------------------------------------|-------------|-------|
//! | nenhum erro                                  | `Fixed`     | sim   |
//! | menos erros                                  | `Improved`  | sim   |
//! | mesmo número, mas os erros-alvo sumiram      | `Changed`   | sim (próxima tentativa manda o erro novo) |
//! | mesmo número e os erros-alvo continuam       | `Unchanged` | não   |
//! | mais erros                                   | `Worse`     | não   |
//!
//! No máximo `max` tentativas por erro ([`Attempts`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::apply::{self, Backup, ChangeSet};
use crate::diagnose::{self, CheckOptions, Diagnostic};

/// Quem roda a checagem. Em produção é o cargo; nos testes, um roteiro.
pub trait Checker {
    fn check(&mut self) -> Result<Vec<Diagnostic>>;
}

pub struct CargoChecker {
    pub root: PathBuf,
    pub opts: CheckOptions,
}

impl Checker for CargoChecker {
    fn check(&mut self) -> Result<Vec<Diagnostic>> {
        diagnose::run_check(&self.root, self.opts)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Fixed,
    Improved,
    Changed,
    Unchanged,
    Worse,
}

impl Verdict {
    /// A alteração fica no disco?
    pub fn keep(self) -> bool {
        matches!(self, Self::Fixed | Self::Improved | Self::Changed)
    }
}

/// Mesmo erro, ainda que em outra linha (o arquivo andou).
pub fn same_error(a: &Diagnostic, b: &Diagnostic) -> bool {
    a.file == b.file && a.code == b.code && a.message == b.message
}

pub fn compare(before: &[Diagnostic], after: &[Diagnostic], targets: &[Diagnostic]) -> Verdict {
    if after.is_empty() {
        Verdict::Fixed
    } else if after.len() < before.len() {
        Verdict::Improved
    } else if after.len() > before.len() {
        Verdict::Worse
    } else if targets.iter().any(|t| after.iter().any(|a| same_error(a, t))) {
        Verdict::Unchanged
    } else {
        Verdict::Changed
    }
}

#[derive(Debug)]
pub struct Outcome {
    pub verdict: Verdict,
    /// Erros vistos com a alteração aplicada.
    pub after: Vec<Diagnostic>,
    /// Erros do estado em que o projeto ficou (`before` se foi desfeita).
    pub current: Vec<Diagnostic>,
    pub reverted: bool,
    /// A cópia dos arquivos originais; `backup.dir` diz onde ela está.
    /// Com `reverted == false`, guardá-lo permite desfazer depois.
    pub backup: Backup,
}

/// Grava `changes`, roda a checagem e desfaz se não melhorou. Se a própria
/// checagem falhar (cargo quebrado), também desfaz e devolve o erro.
pub fn apply_and_verify(
    root: &Path,
    changes: &ChangeSet,
    checker: &mut dyn Checker,
    before: &[Diagnostic],
    targets: &[Diagnostic],
) -> Result<Outcome> {
    let backup = apply::write_changes(root, changes)?;
    let after = match checker.check() {
        Ok(after) => after,
        Err(e) => {
            backup.restore().context("a checagem falhou e não consegui desfazer a alteração")?;
            return Err(e.context("a checagem falhou depois de aplicar; a alteração foi desfeita"));
        }
    };
    let verdict = compare(before, &after, targets);
    let reverted = !verdict.keep();
    if reverted {
        backup.restore()?;
    }
    let current = if reverted { before.to_vec() } else { after.clone() };
    Ok(Outcome { verdict, after, current, reverted, backup })
}

/// Tentativas por erro.
#[derive(Debug)]
pub struct Attempts {
    max: usize,
    counts: HashMap<(PathBuf, Option<String>, String), usize>,
}

impl Attempts {
    pub fn new(max: usize) -> Self {
        Self { max, counts: HashMap::new() }
    }

    /// Registra uma tentativa para `targets` e devolve o número dela (1, 2...),
    /// ou `None` se algum deles já esgotou as tentativas.
    pub fn next(&mut self, targets: &[Diagnostic]) -> Option<usize> {
        let key = |d: &Diagnostic| (d.file.clone(), d.code.clone(), d.message.clone());
        let done = targets.iter().map(|t| self.counts.get(&key(t)).copied().unwrap_or(0)).max().unwrap_or(0);
        if done >= self.max {
            return None;
        }
        for t in targets {
            *self.counts.entry(key(t)).or_default() += 1;
        }
        Some(done + 1)
    }
}

#[cfg(test)]
// `&[a.clone()]` lê melhor nos testes que `slice::from_ref(&a)`.
#[allow(clippy::cloned_ref_to_slice_refs)]
mod tests {
    use super::*;
    use crate::apply::plan_changes;
    use crate::response::FileBlock;
    use crate::slice::{slice_source, SignatureIndex, SliceOptions};
    use std::collections::VecDeque;
    use std::fs;

    fn d(code: &str, msg: &str, line: usize) -> Diagnostic {
        Diagnostic {
            file: "src/main.rs".into(),
            line,
            column: 1,
            end_line: line,
            end_column: 2,
            code: Some(code.into()),
            message: msg.into(),
            label: None,
            notes: vec![],
        }
    }

    #[test]
    fn verdicts() {
        let a = d("E1", "a", 1);
        let b = d("E2", "b", 2);
        let c = d("E3", "c", 3);
        assert_eq!(compare(&[a.clone()], &[], &[a.clone()]), Verdict::Fixed);
        assert_eq!(compare(&[a.clone(), b.clone()], &[b.clone()], &[a.clone()]), Verdict::Improved);
        assert_eq!(compare(&[a.clone()], &[c.clone()], &[a.clone()]), Verdict::Changed);
        assert_eq!(compare(&[a.clone()], &[d("E1", "a", 9)], &[a.clone()]), Verdict::Unchanged, "linha mudou, erro igual");
        assert_eq!(compare(&[a.clone()], &[b, c], &[a]), Verdict::Worse);
        assert!(Verdict::Changed.keep() && !Verdict::Worse.keep() && !Verdict::Unchanged.keep());
    }

    #[test]
    fn attempts_are_capped_per_error() {
        let mut at = Attempts::new(3);
        let a = d("E1", "a", 1);
        assert_eq!(at.next(&[a.clone()]), Some(1));
        assert_eq!(at.next(&[d("E1", "a", 7)]), Some(2), "mesma identidade em outra linha");
        assert_eq!(at.next(&[a.clone()]), Some(3));
        assert_eq!(at.next(&[a.clone()]), None);
        assert_eq!(at.next(&[d("E2", "b", 1)]), Some(1));
        assert_eq!(at.next(&[a, d("E3", "c", 1)]), None, "grupo com um erro esgotado");
    }

    struct Script(VecDeque<Result<Vec<Diagnostic>>>);
    impl Checker for Script {
        fn check(&mut self) -> Result<Vec<Diagnostic>> {
            self.0.pop_front().expect("checagem a mais")
        }
    }

    const SRC: &str = "fn main() {\n    let x: i32 = \"a\";\n}\n";

    fn setup() -> (tempfile::TempDir, ChangeSet, Diagnostic) {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
        )
        .unwrap();
        fs::write(dir.path().join("src/main.rs"), SRC).unwrap();
        let s = slice_source(Path::new("src/main.rs"), SRC, 2, &[], &SignatureIndex::default(), &SliceOptions::default());
        let fix = FileBlock {
            path: "src/main.rs".into(),
            item: "main".into(),
            code: "fn main() {\n    let _x: i32 = 1;\n}".into(),
        };
        let cs = plan_changes(dir.path(), &s, &[fix]).unwrap();
        (dir, cs, d("E0308", "mismatched types", 2))
    }

    #[test]
    fn worse_result_is_reverted() {
        let (dir, cs, target) = setup();
        let mut checker = Script(VecDeque::from([Ok(vec![d("E1", "x", 1), d("E2", "y", 2)])]));
        let out = apply_and_verify(dir.path(), &cs, &mut checker, &[target.clone()], &[target.clone()]).unwrap();
        assert_eq!(out.verdict, Verdict::Worse);
        assert!(out.reverted);
        assert_eq!(out.current, [target]);
        assert_eq!(fs::read_to_string(dir.path().join("src/main.rs")).unwrap(), SRC);
    }

    #[test]
    fn failed_check_is_reverted_and_reported() {
        let (dir, cs, target) = setup();
        let mut checker = Script(VecDeque::from([Err(anyhow::anyhow!("cargo sumiu"))]));
        let err = apply_and_verify(dir.path(), &cs, &mut checker, &[target.clone()], &[target]).unwrap_err();
        assert!(format!("{err:#}").contains("cargo sumiu"));
        assert_eq!(fs::read_to_string(dir.path().join("src/main.rs")).unwrap(), SRC);
    }

    /// Ciclo real: cargo check acha o erro, a correção é aplicada e o cargo confirma.
    #[test]
    fn real_cargo_fix_is_kept() {
        let (dir, cs, _) = setup();
        let mut checker = CargoChecker { root: dir.path().to_path_buf(), opts: CheckOptions::default() };
        let before = checker.check().unwrap();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].code.as_deref(), Some("E0308"));

        let out = apply_and_verify(dir.path(), &cs, &mut checker, &before, &before).unwrap();
        assert_eq!(out.verdict, Verdict::Fixed);
        assert!(!out.reverted);
        assert!(fs::read_to_string(dir.path().join("src/main.rs")).unwrap().contains("let _x: i32 = 1;"));
        assert!(out.backup.dir.join("src/main.rs").is_file());
    }
}
