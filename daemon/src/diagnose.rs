//! Passo 1 do agente: rodar `cargo check` (ou clippy) e extrair só os erros.
//!
//! A saída `--message-format=json` do cargo tem uma mensagem JSON por linha.
//! Daqui só saem erros (`level == "error"`) com arquivo, linha, coluna, código
//! e texto, sem duplicatas e em ordem estável (arquivo, linha, coluna).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::safety::AllowedCommand;

/// Quantas notas (`help:`/`note:`) do compilador guardar por erro.
/// Elas costumam dizer a correção, mas custam tokens.
const MAX_NOTES: usize = 3;

/// Um erro de compilação, já reduzido ao que o prompt precisa.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    /// Caminho como o cargo informa (relativo à raiz do workspace).
    pub file: PathBuf,
    /// Linha e coluna do início do trecho principal, a partir de 1.
    pub line: usize,
    pub column: usize,
    pub end_line: usize,
    pub end_column: usize,
    /// Código do erro (`E0308`, `clippy::...`), quando houver.
    pub code: Option<String>,
    /// Mensagem principal do compilador.
    pub message: String,
    /// Rótulo do trecho principal (`expected `i32`, found `&str``).
    pub label: Option<String>,
    /// Notas filhas (`help:`/`note:`), no máximo [`MAX_NOTES`].
    pub notes: Vec<String>,
}

impl Diagnostic {
    /// `E0308 mismatched types` ou só a mensagem, se não houver código.
    pub fn headline(&self) -> String {
        match &self.code {
            Some(code) => format!("{code} {}", self.message),
            None => self.message.clone(),
        }
    }

    /// Identificadores citados entre crases na mensagem, no rótulo e nas notas
    /// (por exemplo, `Bar` em "no method named `foo` found for struct `Bar`").
    /// O recorte usa isso para incluir as assinaturas de que o erro fala.
    pub fn idents(&self) -> Vec<String> {
        let mut texts = vec![self.message.as_str()];
        texts.extend(self.label.as_deref());
        texts.extend(self.notes.iter().map(String::as_str));

        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for text in texts {
            for quoted in text.split('`').skip(1).step_by(2) {
                for word in quoted.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
                    let is_ident = word
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_alphabetic() || c == '_');
                    if is_ident && seen.insert(word.to_string()) {
                        out.push(word.to_string());
                    }
                }
            }
        }
        out
    }
}

/// Opções da checagem.
#[derive(Debug, Clone, Copy, Default)]
pub struct CheckOptions {
    /// Roda `cargo clippy` em vez de `cargo check`.
    pub clippy: bool,
    /// Inclui testes, exemplos e benches (`--all-targets`).
    pub all_targets: bool,
}

/// Roda `cargo check --message-format=json` em `root` e devolve os erros.
///
/// O comando é fixo e os argumentos vão separados, sem shell. Se o cargo
/// falhar sem emitir nenhum diagnóstico (por exemplo, `Cargo.toml` inválido),
/// devolve erro com o final do stderr.
pub fn run_check(root: &Path, opts: CheckOptions) -> Result<Vec<Diagnostic>> {
    let allowed = if opts.clippy {
        AllowedCommand::Clippy { all_targets: opts.all_targets }
    } else {
        AllowedCommand::Check { all_targets: opts.all_targets }
    };
    let out = allowed
        .command(root)
        .output()
        .with_context(|| format!("não consegui executar cargo em {}", root.display()))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let diagnostics = parse_cargo_json(&stdout);

    if !out.status.success() && diagnostics.is_empty() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("cargo falhou sem diagnósticos:\n{}", tail(&stderr, 20));
    }
    Ok(diagnostics)
}

/// Converte a saída JSON do cargo (uma mensagem por linha) em erros
/// deduplicados e ordenados. Linhas que não são JSON, avisos e mensagens sem
/// trecho de código (como "aborting due to previous error") são ignorados.
pub fn parse_cargo_json(stdout: &str) -> Vec<Diagnostic> {
    let mut seen = HashSet::new();
    let mut out: Vec<Diagnostic> = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<CargoLine>(line).ok())
        .filter(|l| l.reason == "compiler-message")
        .filter_map(|l| l.message)
        .filter(|m| m.level == "error")
        .filter_map(to_diagnostic)
        .filter(|d| {
            seen.insert((
                d.file.clone(),
                d.line,
                d.column,
                d.code.clone(),
                d.message.clone(),
            ))
        })
        .collect();

    out.sort_by(|a, b| {
        (&a.file, a.line, a.column, &a.code, &a.message)
            .cmp(&(&b.file, b.line, b.column, &b.code, &b.message))
    });
    out
}

fn to_diagnostic(msg: RustcMessage) -> Option<Diagnostic> {
    let primary = msg.spans.iter().find(|s| s.is_primary)?;
    let span = local_span(primary);

    let mut notes: Vec<String> = Vec::new();
    for child in &msg.children {
        let text = child.message.trim();
        let note = format!("{}: {text}", child.level);
        if !text.is_empty() && !notes.contains(&note) {
            notes.push(note);
        }
        if notes.len() == MAX_NOTES {
            break;
        }
    }

    Some(Diagnostic {
        file: PathBuf::from(&span.file_name),
        line: span.line_start,
        column: span.column_start,
        end_line: span.line_end,
        end_column: span.column_end,
        code: msg.code.map(|c| c.code),
        message: msg.message,
        label: primary.label.clone().filter(|l| !l.is_empty()),
        notes,
    })
}

/// Se o erro aponta para dentro de uma macro de fora do projeto (caminho
/// absoluto, como a std ou `~/.cargo/registry`), sobe pela cadeia de expansão
/// até o ponto do projeto que chamou a macro.
fn local_span(span: &RustcSpan) -> &RustcSpan {
    let mut current = span;
    while Path::new(&current.file_name).is_absolute() || current.file_name.starts_with('<') {
        match &current.expansion {
            Some(exp) => current = &exp.span,
            None => return span,
        }
    }
    current
}

fn tail(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

// Formato JSON do cargo/rustc (só os campos usados).

#[derive(Deserialize)]
struct CargoLine {
    reason: String,
    #[serde(default)]
    message: Option<RustcMessage>,
}

#[derive(Deserialize)]
struct RustcMessage {
    message: String,
    level: String,
    #[serde(default)]
    code: Option<RustcCode>,
    #[serde(default)]
    spans: Vec<RustcSpan>,
    #[serde(default)]
    children: Vec<RustcMessage>,
}

#[derive(Deserialize)]
struct RustcCode {
    code: String,
}

#[derive(Deserialize)]
struct RustcSpan {
    file_name: String,
    line_start: usize,
    line_end: usize,
    column_start: usize,
    column_end: usize,
    is_primary: bool,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    expansion: Option<Box<RustcExpansion>>,
}

#[derive(Deserialize)]
struct RustcExpansion {
    span: RustcSpan,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn span(file: &str, line: usize, col: usize, primary: bool, label: Option<&str>) -> serde_json::Value {
        json!({
            "file_name": file, "byte_start": 0, "byte_end": 1,
            "line_start": line, "line_end": line,
            "column_start": col, "column_end": col + 3,
            "is_primary": primary, "label": label, "expansion": null, "text": []
        })
    }

    fn compiler_msg(level: &str, code: Option<&str>, message: &str, spans: Vec<serde_json::Value>, children: Vec<serde_json::Value>) -> String {
        json!({
            "reason": "compiler-message",
            "package_id": "demo 0.1.0",
            "target": {"name": "demo"},
            "message": {
                "$message_type": "diagnostic",
                "message": message,
                "code": code.map(|c| json!({"code": c, "explanation": "..."})),
                "level": level,
                "spans": spans,
                "children": children,
                "rendered": "ignored"
            }
        })
        .to_string()
    }

    fn child(level: &str, message: &str) -> serde_json::Value {
        json!({"message": message, "level": level, "code": null, "spans": [], "children": []})
    }

    #[test]
    fn parses_error_with_code_span_label_and_notes() {
        let out = compiler_msg(
            "error",
            Some("E0308"),
            "mismatched types",
            vec![
                span("src/main.rs", 3, 18, true, Some("expected `i32`, found `&str`")),
                span("src/main.rs", 3, 12, false, Some("expected due to this")),
            ],
            vec![child("help", "consider parsing the string")],
        );
        let diags = parse_cargo_json(&out);
        assert_eq!(
            diags,
            vec![Diagnostic {
                file: PathBuf::from("src/main.rs"),
                line: 3,
                column: 18,
                end_line: 3,
                end_column: 21,
                code: Some("E0308".into()),
                message: "mismatched types".into(),
                label: Some("expected `i32`, found `&str`".into()),
                notes: vec!["help: consider parsing the string".into()],
            }]
        );
        assert_eq!(diags[0].headline(), "E0308 mismatched types");
    }

    #[test]
    fn ignores_warnings_other_reasons_spanless_and_garbage() {
        let lines = [
            "não é json",
            &json!({"reason": "compiler-artifact", "package_id": "x"}).to_string(),
            &compiler_msg("warning", None, "unused variable", vec![span("src/a.rs", 1, 1, true, None)], vec![]),
            &compiler_msg("error", None, "aborting due to 2 previous errors", vec![], vec![]),
            &json!({"reason": "build-finished", "success": false}).to_string(),
        ];
        assert!(parse_cargo_json(&lines.join("\n")).is_empty());
    }

    #[test]
    fn deduplicates_and_sorts_by_file_line_column() {
        let e = |file: &str, line, col, msg: &str| {
            compiler_msg("error", Some("E0425"), msg, vec![span(file, line, col, true, None)], vec![])
        };
        let out = [
            e("src/b.rs", 1, 1, "x"),
            e("src/a.rs", 9, 5, "y"),
            e("src/a.rs", 2, 7, "z"),
            e("src/a.rs", 9, 5, "y"), // duplicado (ex.: lib e bin do mesmo crate)
        ]
        .join("\n");
        let got: Vec<_> = parse_cargo_json(&out)
            .into_iter()
            .map(|d| (d.file.display().to_string(), d.line, d.column))
            .collect();
        assert_eq!(
            got,
            vec![("src/a.rs".into(), 2, 7), ("src/a.rs".into(), 9, 5), ("src/b.rs".into(), 1, 1)]
        );
    }

    #[test]
    fn follows_macro_expansion_back_to_project_file() {
        let mut inside_std = span("/rustc/abc/library/core/src/macros/mod.rs", 40, 9, true, Some("in macro"));
        inside_std["expansion"] = json!({
            "span": span("src/lib.rs", 12, 5, false, None),
            "macro_decl_name": "assert_eq!",
            "def_site_span": null
        });
        let out = compiler_msg("error", Some("E0369"), "binary operation `==` cannot be applied", vec![inside_std], vec![]);
        let d = &parse_cargo_json(&out)[0];
        assert_eq!((d.file.to_str().unwrap(), d.line, d.column), ("src/lib.rs", 12, 5));
    }

    #[test]
    fn caps_and_deduplicates_notes() {
        let children = vec![
            child("note", "a"),
            child("note", "a"),
            child("help", "b"),
            child("help", "c"),
            child("help", "d"),
        ];
        let out = compiler_msg("error", None, "boom", vec![span("src/a.rs", 1, 1, true, None)], children);
        assert_eq!(parse_cargo_json(&out)[0].notes, ["note: a", "help: b", "help: c"]);
    }

    #[test]
    fn extracts_backticked_identifiers() {
        let d = Diagnostic {
            file: "src/a.rs".into(),
            line: 1,
            column: 1,
            end_line: 1,
            end_column: 1,
            code: Some("E0599".into()),
            message: "no method named `area` found for struct `Square` in the current scope".into(),
            label: Some("method not found in `Square`".into()),
            notes: vec!["help: items from traits: `Shape::area`, `&'a str`".into()],
        };
        assert_eq!(d.idents(), ["area", "Square", "Shape", "a", "str"]);
    }

    /// Roda o cargo de verdade num projeto temporário com dois erros.
    #[test]
    fn run_check_on_real_project() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
        )
        .unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/main.rs"),
            "fn main() {\n    let x: i32 = \"texto\";\n    println!(\"{}\", y);\n}\n",
        )
        .unwrap();

        let diags = run_check(dir.path(), CheckOptions::default()).unwrap();
        let summary: Vec<_> = diags
            .iter()
            .map(|d| (d.file.to_str().unwrap(), d.line, d.code.as_deref()))
            .collect();
        assert_eq!(
            summary,
            vec![("src/main.rs", 2, Some("E0308")), ("src/main.rs", 3, Some("E0425"))]
        );
    }

    #[test]
    fn run_check_reports_broken_manifest() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "isto não é toml [").unwrap();
        let err = run_check(dir.path(), CheckOptions::default()).unwrap_err();
        assert!(err.to_string().contains("cargo falhou sem diagnósticos"), "{err}");
    }
}
