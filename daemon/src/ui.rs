//! Interface de terminal, no estilo de uma sessão do Claude Code:
//! `●` para cada etapa, `⎿` para os detalhes, diff colorido e confirmação.

use std::io::{BufRead, IsTerminal, Write};

use crate::agent::{Approval, Confirm, Event, Report, Ui};
use crate::apply::ChangeSet;
use crate::verify::Verdict;

pub struct TermUi {
    color: bool,
}

impl TermUi {
    pub fn new() -> Self {
        let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        Self { color }
    }

    fn paint(&self, code: &str, text: &str) -> String {
        if self.color { format!("\x1b[{code}m{text}\x1b[0m") } else { text.to_string() }
    }

    pub fn bold(&self, t: &str) -> String { self.paint("1", t) }
    pub fn dim(&self, t: &str) -> String { self.paint("2", t) }
    pub fn green(&self, t: &str) -> String { self.paint("32", t) }
    pub fn red(&self, t: &str) -> String { self.paint("31", t) }
    pub fn yellow(&self, t: &str) -> String { self.paint("33", t) }
    pub fn cyan(&self, t: &str) -> String { self.paint("36", t) }

    pub fn step(&self, text: &str) {
        println!("{} {}", self.cyan("●"), self.bold(text));
    }

    pub fn detail(&self, text: &str) {
        println!("  {} {}", self.dim("⎿"), text);
    }

    pub fn info(&self, text: &str) {
        println!("{}", self.dim(text));
    }

    pub fn error(&self, text: &str) {
        println!("{} {}", self.red("✘"), text);
    }

    pub fn print_diff(&self, diff: &str) {
        for line in diff.lines() {
            let painted = if line.starts_with("+++") || line.starts_with("---") {
                self.bold(line)
            } else if line.starts_with('+') {
                self.green(line)
            } else if line.starts_with('-') {
                self.red(line)
            } else if line.starts_with("@@") {
                self.cyan(line)
            } else {
                self.dim(line)
            };
            println!("    {painted}");
        }
    }

    fn summary(&self, r: &Report) {
        let fixed = r.initial.saturating_sub(r.remaining);
        let tokens = format!("~{} tokens enviados, ~{} recebidos", r.tokens_sent, r.tokens_received);
        if let Some(why) = &r.aborted {
            self.error(&format!("Parei: {why}. Restam {} erro(s).", r.remaining));
        } else if r.initial == 0 {
            println!("{} {}", self.green("✔"), "Nenhum erro: o projeto compila.");
        } else if r.remaining == 0 {
            println!("{} {}", self.green("✔"), self.bold(&format!("Pronto: {fixed} erro(s) corrigido(s).")));
        } else {
            println!("{} {}", self.yellow("!"), self.bold(&format!("{fixed} de {} corrigido(s); restam {}.", r.initial, r.remaining)));
        }
        for (item, reason) in &r.skipped {
            self.detail(&format!("{}: {reason}", self.yellow(item)));
        }
        if r.tokens_sent + r.tokens_received > 0 {
            self.detail(&self.dim(&tokens));
        }
    }
}

impl Default for TermUi {
    fn default() -> Self {
        Self::new()
    }
}

impl Ui for TermUi {
    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Checking => self.step("Rodando cargo check…"),
            Event::Found { errors: 0 } => self.detail("nenhum erro"),
            Event::Found { errors } => self.detail(&format!("{errors} erro(s)")),
            Event::WaitingExtension { port_hint } => {
                self.detail(&self.yellow("aguardando a extensão do navegador conectar…"));
                if !port_hint.is_empty() {
                    self.detail(&self.dim(port_hint));
                }
            }
            Event::Working { item, file, errors, attempt, max } => {
                self.step(&format!("Corrigindo {item} ({}) — tentativa {attempt}/{max}", file.display()));
                for d in errors {
                    self.detail(&format!("{} {}:{}", d.headline(), d.file.display(), d.line));
                }
            }
            Event::Sending { cached: true, .. } => self.detail("resposta já conhecida (cache); nada enviado"),
            Event::Sending { tokens, .. } => self.detail(&format!("enviando ~{tokens} tokens ao Gemini…")),
            Event::Received { tokens } => self.detail(&format!("resposta recebida (~{tokens} tokens)")),
            Event::Needs { text } => self.detail(&format!("o Gemini pediu: {text}")),
            Event::Proposed { diff } => {
                self.detail("alteração proposta:");
                self.print_diff(diff);
            }
            Event::NoChange => self.detail(&self.yellow("a resposta não mudou o código")),
            Event::Rejected { reason } => self.detail(&self.yellow(&format!("resposta rejeitada: {reason}"))),
            Event::Verdict { verdict, before, after, reverted, backup } => {
                let (mark, text) = match verdict {
                    Verdict::Fixed => (self.green("✔"), "todos os erros foram corrigidos".to_string()),
                    Verdict::Improved => (self.green("✔"), format!("erros: {before} → {after}; alteração mantida")),
                    Verdict::Changed => (self.green("✔"), format!("o erro sumiu, mas surgiu outro (erros: {before} → {after}); mantida")),
                    Verdict::Unchanged => (self.yellow("↺"), "o erro continua; alteração desfeita".to_string()),
                    Verdict::Worse => (self.red("↺"), format!("piorou (erros: {before} → {after}); alteração desfeita")),
                };
                self.detail(&format!("{mark} {text}"));
                if !reverted {
                    self.detail(&self.dim(&format!("backup em {}", backup.display())));
                }
            }
            Event::Skipped { item, reason } => self.detail(&format!("{} {}: {reason}", self.yellow("pulado"), item)),
            Event::Tool { name, summary } => self.detail(&format!("{} {name} {}", self.cyan("▸"), self.dim(summary))),
            Event::Done(report) => self.summary(report),
        }
    }

    fn confirm(&mut self, changes: &ChangeSet) -> Confirm {
        let files: Vec<String> = changes.files.iter().map(|f| f.path.display().to_string()).collect();
        print!("  {} Aplicar em {}? [{}]im / [{}]ão / [{}]odas: ", self.cyan("?"), files.join(", "), self.bold("s"), self.bold("n"), self.bold("t"));
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        let read = tokio::task::block_in_place(|| std::io::stdin().lock().read_line(&mut line));
        if !matches!(read, Ok(n) if n > 0) {
            println!();
            return Confirm::No;
        }
        match line.trim().to_lowercase().as_str() {
            "s" | "sim" | "y" | "yes" => Confirm::Yes,
            "t" | "todas" | "a" | "all" => Confirm::All,
            _ => Confirm::No,
        }
    }

    fn approve(&mut self, approval: &Approval<'_>) -> bool {
        let (title, detail) = (escape_control(approval.title), escape_control(approval.detail));
        println!("{} {}", self.yellow("●"), self.bold(&title));
        if detail.contains("\n--- ") || detail.starts_with("--- ") {
            self.print_diff(&detail);
        } else {
            for line in detail.lines() {
                println!("    {line}");
            }
        }
        print!("  {} Permitir? [{}]im / [{}]ão: ", self.cyan("?"), self.bold("s"), self.bold("n"));
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        let read = tokio::task::block_in_place(|| std::io::stdin().lock().read_line(&mut line));
        if !matches!(read, Ok(n) if n > 0) {
            println!();
            return false;
        }
        matches!(line.trim().to_lowercase().as_str(), "s" | "sim" | "y" | "yes")
    }
}

/// Texto do Gemini que vai ao terminal sem poder esconder nada: `\r`, ESC e outros controles viram texto visível.
pub fn escape_control(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' | '\t' => out.push(c),
            '\r' => out.push_str("\\r"),
            '\x1b' => out.push_str("\\x1b"),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Para `gemfix ask`: só a resposta vai para a saída; os avisos vão para o stderr.
pub struct QuietUi;

impl Ui for QuietUi {
    fn event(&mut self, event: Event<'_>) {
        if let Event::WaitingExtension { .. } = event {
            eprintln!("aguardando a extensão do navegador conectar…");
        }
    }

    fn confirm(&mut self, _: &ChangeSet) -> Confirm {
        Confirm::No
    }
}

#[cfg(test)]
mod tests {
    use super::escape_control;

    #[test]
    fn escape_control_mostra_o_que_o_terminal_esconderia() {
        assert_eq!(escape_control("ls\r rm -rf x\x1b[2K\tok\nfim"), "ls\\r rm -rf x\\x1b[2K\tok\nfim");
    }
}
