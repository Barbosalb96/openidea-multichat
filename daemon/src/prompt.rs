//! Passo 3 do agente: montar o pedido ao Gemini, sem texto extra.
//!
//! Erros que caem no mesmo item viram uma tarefa só (um pedido em vez de
//! vários). O contexto já enviado na conversa não é repetido, e o
//! follow-up leva só o erro novo e o recorte novo.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::ops::Range;
use std::path::PathBuf;

use crate::diagnose::Diagnostic;
use crate::slice::Slice;

/// Um pedido: um ou mais erros no mesmo recorte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub diagnostics: Vec<Diagnostic>,
    pub slice: Slice,
}

/// Junta os erros que caem no mesmo recorte (mesmo arquivo e mesmos bytes),
/// na ordem em que aparecem. As assinaturas dos recortes se somam, sem repetir.
pub fn group_by_item(items: Vec<(Diagnostic, Slice)>) -> Vec<Task> {
    let mut tasks: Vec<Task> = Vec::new();
    let mut index: HashMap<(PathBuf, Range<usize>), usize> = HashMap::new();
    for (diag, slice) in items {
        let key = (slice.file.clone(), slice.byte_range.clone());
        match index.get(&key) {
            Some(&i) => {
                let task = &mut tasks[i];
                if !task.diagnostics.contains(&diag) {
                    task.diagnostics.push(diag);
                }
                for sig in slice.signatures {
                    if !task.slice.signatures.contains(&sig) {
                        task.slice.signatures.push(sig);
                    }
                }
            }
            None => {
                index.insert(key, tasks.len());
                tasks.push(Task { diagnostics: vec![diag], slice });
            }
        }
    }
    tasks
}

/// O que já foi enviado nesta conversa do Gemini.
#[derive(Debug, Default, Clone)]
pub struct SentContext {
    signatures: HashSet<String>,
}

impl SentContext {
    /// Assinaturas ainda não enviadas; marca-as como enviadas.
    fn take_new<'a>(&mut self, sigs: &'a [String]) -> Vec<&'a str> {
        sigs.iter()
            .filter(|s| self.signatures.insert((*s).clone()))
            .map(String::as_str)
            .collect()
    }
}

/// Primeiro pedido de uma tarefa, no template completo.
pub fn build_prompt(task: &Task, sent: &mut SentContext) -> String {
    let s = &task.slice;
    let file = display_path(&s.file);
    let many = task.diagnostics.len() > 1;

    let mut out = String::from("Você corrige código Rust. Responda SOMENTE no formato indicado.\n\n");
    write_errors(&mut out, &task.diagnostics);
    write_snippet(&mut out, s, &file);

    let sigs = sent.take_new(&s.signatures);
    if !sigs.is_empty() {
        out.push_str("CONTEXTO (somente assinaturas):\n");
        out.push_str(&sigs.join("\n"));
        out.push_str("\n\n");
    }

    let _ = write!(
        out,
        "TAREFA: corrija {} alterando o mínimo possível.\n\n\
         FORMATO DA RESPOSTA:\n\
         <<<ARQUIVO caminho=\"{file}\" item=\"{item}\">>>\n\
         {PLACEHOLDER_CODE}\n\
         <<<FIM>>>\n\
         Para outro item, repita o bloco. Se faltar contexto, responda só:\n\
         <<<PRECISO_DE>>> {PLACEHOLDER_NEED} <<<FIM>>>\n\
         Nenhuma explicação fora dos blocos.",
        if many { "os erros" } else { "o erro" },
        item = s.item_name,
    );
    out
}

/// Nova tentativa na mesma conversa: só o erro novo, o recorte novo e as
/// assinaturas que ainda não foram enviadas. O formato o Gemini já tem.
/// `note` diz por que a tentativa anterior não valeu (o que ela causou).
pub fn build_followup(task: &Task, sent: &mut SentContext, note: Option<&str>) -> String {
    short_prompt("A correção não resolveu. Responda SOMENTE no mesmo formato.", task, sent, note)
}

/// Outro erro na mesma conversa (o formato já foi enviado).
pub fn build_next(task: &Task, sent: &mut SentContext) -> String {
    short_prompt("Outro erro. Responda SOMENTE no mesmo formato.", task, sent, None)
}

fn short_prompt(header: &str, task: &Task, sent: &mut SentContext, note: Option<&str>) -> String {
    let s = &task.slice;
    let file = display_path(&s.file);
    let mut out = format!("{header}\n\n");
    if let Some(note) = note {
        let _ = write!(out, "{note}\n\n");
    }
    write_errors(&mut out, &task.diagnostics);
    write_snippet(&mut out, s, &file);
    let sigs = sent.take_new(&s.signatures);
    if !sigs.is_empty() {
        out.push_str("CONTEXTO (somente assinaturas):\n");
        out.push_str(&sigs.join("\n"));
        out.push_str("\n\n");
    }
    let _ = write!(out, "<<<ARQUIVO caminho=\"{file}\" item=\"{}\">>>", s.item_name);
    out
}

/// Texto que o próprio template usa como exemplo. Se a leitura do DOM pegar o
/// pedido junto com a resposta, o parser ignora blocos com esse conteúdo.
pub const PLACEHOLDER_CODE: &str = "(código completo apenas do item alterado)";
pub const PLACEHOLDER_NEED: &str = "o que falta";

fn write_errors(out: &mut String, diags: &[Diagnostic]) {
    out.push_str(if diags.len() > 1 { "ERROS (cargo check):\n" } else { "ERRO (cargo check):\n" });
    for d in diags {
        out.push_str(&d.headline());
        if let Some(label) = &d.label {
            let _ = write!(out, ": {label}");
        }
        let _ = writeln!(out, "\nem {}:{}:{}", display_path(&d.file), d.line, d.column);
        for note in &d.notes {
            let _ = writeln!(out, "{note}");
        }
        out.push('\n');
    }
}

fn write_snippet(out: &mut String, s: &Slice, file: &str) {
    let _ = write!(
        out,
        "TRECHO (linhas {}-{} de {file}):\n{}\n\n",
        s.start_line,
        s.end_line,
        s.code.trim_end_matches(['\n', '\r']),
    );
}

fn display_path(p: &std::path::Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// Estimativa simples de tokens: caracteres / 4, arredondado para cima.
pub fn estimate_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4)
}

/// Chave de cache de uma tarefa: erros (sem linha/coluna, que mudam quando o
/// arquivo anda) + o código do recorte. FNV-1a de 64 bits, estável entre
/// execuções e versões do Rust, para poder ir a disco depois.
pub fn cache_key(task: &Task) -> u64 {
    let mut h = Fnv::new();
    for d in &task.diagnostics {
        h.write(display_path(&d.file).as_bytes());
        h.write(d.code.as_deref().unwrap_or("").as_bytes());
        h.write(d.message.as_bytes());
        h.write(d.label.as_deref().unwrap_or("").as_bytes());
    }
    h.write(task.slice.item_name.as_bytes());
    h.write(task.slice.code.as_bytes());
    h.finish()
}

struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
        // Separador, para ("ab","c") != ("a","bc").
        self.0 ^= 0xff;
        self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

/// Respostas já recebidas, por [`cache_key`]. Em memória.
#[derive(Debug, Default)]
pub struct PromptCache {
    answers: HashMap<u64, String>,
}

impl PromptCache {
    pub fn get(&self, task: &Task) -> Option<&str> {
        self.answers.get(&cache_key(task)).map(String::as_str)
    }

    pub fn insert(&mut self, task: &Task, answer: String) {
        self.answers.insert(cache_key(task), answer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slice::SliceKind;

    fn diag(line: usize, code: &str, msg: &str, label: Option<&str>) -> Diagnostic {
        Diagnostic {
            file: "src/main.rs".into(),
            line,
            column: 18,
            end_line: line,
            end_column: 20,
            code: Some(code.into()),
            message: msg.into(),
            label: label.map(Into::into),
            notes: vec![],
        }
    }

    fn slice(range: Range<usize>, sigs: &[&str]) -> Slice {
        Slice {
            file: "src/main.rs".into(),
            kind: SliceKind::Item,
            item_name: "main".into(),
            start_line: 4,
            end_line: 6,
            byte_range: range,
            code: "fn main() {\n    let d: i32 = 1.0;\n}\n".into(),
            signatures: sigs.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn prompt_matches_template_exactly() {
        let task = Task {
            diagnostics: vec![diag(5, "E0308", "mismatched types", Some("expected `i32`, found `f64`"))],
            slice: slice(0..40, &["pub struct Ponto { pub x: f64 }"]),
        };
        let got = build_prompt(&task, &mut SentContext::default());
        let want = "\
Você corrige código Rust. Responda SOMENTE no formato indicado.

ERRO (cargo check):
E0308 mismatched types: expected `i32`, found `f64`
em src/main.rs:5:18

TRECHO (linhas 4-6 de src/main.rs):
fn main() {
    let d: i32 = 1.0;
}

CONTEXTO (somente assinaturas):
pub struct Ponto { pub x: f64 }

TAREFA: corrija o erro alterando o mínimo possível.

FORMATO DA RESPOSTA:
<<<ARQUIVO caminho=\"src/main.rs\" item=\"main\">>>
(código completo apenas do item alterado)
<<<FIM>>>
Para outro item, repita o bloco. Se faltar contexto, responda só:
<<<PRECISO_DE>>> o que falta <<<FIM>>>
Nenhuma explicação fora dos blocos.";
        assert_eq!(got, want);
    }

    #[test]
    fn groups_errors_of_same_item_and_merges_signatures() {
        let tasks = group_by_item(vec![
            (diag(5, "E0308", "a", None), slice(0..40, &["struct A;"])),
            (diag(9, "E0425", "b", None), Slice { byte_range: 50..90, ..slice(0..0, &[]) }),
            (diag(6, "E0599", "c", None), slice(0..40, &["struct A;", "struct B;"])),
        ]);
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].diagnostics.len(), 2);
        assert_eq!(tasks[0].slice.signatures, ["struct A;", "struct B;"]);

        let p = build_prompt(&tasks[0], &mut SentContext::default());
        assert!(p.contains("ERROS (cargo check):\nE0308 a\nem src/main.rs:5:18\n\nE0599 c\nem src/main.rs:6:18\n\n"));
        assert!(p.contains("TAREFA: corrija os erros alterando"));
    }

    #[test]
    fn omits_empty_context_and_never_resends_signatures() {
        let mut sent = SentContext::default();
        let t1 = Task { diagnostics: vec![diag(5, "E1", "x", None)], slice: slice(0..40, &["struct A;"]) };
        assert!(build_prompt(&t1, &mut sent).contains("struct A;"));

        let t2 = Task { diagnostics: vec![diag(5, "E2", "y", None)], slice: slice(0..40, &["struct A;", "fn f();"]) };
        let follow = build_followup(&t2, &mut sent, None);
        assert!(!follow.contains("struct A;"), "{follow}");
        assert!(follow.contains("CONTEXTO (somente assinaturas):\nfn f();\n"));
        assert!(follow.starts_with("A correção não resolveu."));
        assert!(follow.ends_with("<<<ARQUIVO caminho=\"src/main.rs\" item=\"main\">>>"));
        assert!(!follow.contains("FORMATO DA RESPOSTA"));

        let noted = build_followup(&t2, &mut SentContext::default(), Some("Sua correção anterior gerou: E0599 x"));
        assert!(noted.starts_with("A correção não resolveu. Responda SOMENTE no mesmo formato.\n\nSua correção anterior gerou: E0599 x\n\nERRO"));
        let next = build_next(&t2, &mut SentContext::default());
        assert!(next.starts_with("Outro erro. Responda SOMENTE no mesmo formato.\n\nERRO"));

        let t3 = Task { diagnostics: vec![diag(5, "E3", "z", None)], slice: slice(0..40, &["fn f();"]) };
        assert!(!build_prompt(&t3, &mut sent).contains("CONTEXTO"));
    }

    #[test]
    fn notes_follow_location() {
        let mut d = diag(5, "E0308", "m", None);
        d.notes = vec!["help: use `as`".into()];
        let t = Task { diagnostics: vec![d], slice: slice(0..1, &[]) };
        assert!(build_prompt(&t, &mut SentContext::default())
            .contains("E0308 m\nem src/main.rs:5:18\nhelp: use `as`\n\nTRECHO"));
    }

    #[test]
    fn tokens_are_chars_over_four() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
        assert_eq!(estimate_tokens("ação"), 1); // caracteres, não bytes
    }

    #[test]
    fn cache_ignores_line_shift_but_not_code() {
        let a = Task { diagnostics: vec![diag(5, "E1", "x", None)], slice: slice(0..40, &[]) };
        let moved = Task { diagnostics: vec![diag(50, "E1", "x", None)], slice: Slice { start_line: 40, ..slice(100..140, &[]) } };
        let edited = Task { diagnostics: a.diagnostics.clone(), slice: Slice { code: "fn main() {}".into(), ..slice(0..40, &[]) } };
        assert_eq!(cache_key(&a), cache_key(&moved));
        assert_ne!(cache_key(&a), cache_key(&edited));

        let mut cache = PromptCache::default();
        assert!(cache.get(&a).is_none());
        cache.insert(&a, "resposta".into());
        assert_eq!(cache.get(&moved), Some("resposta"));
        assert!(cache.get(&edited).is_none());
    }
}
