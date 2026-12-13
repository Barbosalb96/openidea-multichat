//! Passos 1 e 2: diagnóstico, recorte e prompt. A CLI completa (clap) vem no passo 5.
//!
//! Uso: `gemfix [raiz-do-projeto]` imprime o pedido que iria ao Gemini para
//! cada grupo de erros (erros no mesmo item viram um pedido só).

use std::path::PathBuf;

use anyhow::{Context, Result};
use gemfix::diagnose::{self, CheckOptions};
use gemfix::prompt::{self, SentContext};
use gemfix::slice::{self, SignatureIndex, SliceOptions};

fn main() -> Result<()> {
    let root = match std::env::args().nth(1) {
        Some(p) => PathBuf::from(p),
        None => std::env::current_dir()?,
    };
    let root = root.canonicalize().with_context(|| format!("raiz inválida: {}", root.display()))?;

    let diags = diagnose::run_check(&root, CheckOptions::default())?;
    let opts = SliceOptions::default();
    let mut sliced = Vec::new();
    for d in diags {
        let path = root.join(&d.file);
        let source = std::fs::read_to_string(&path)
            .with_context(|| format!("não consegui ler {}", path.display()))?;
        let index = SignatureIndex::for_crate_of(&root, &d.file);
        let s = slice::slice_source(&d.file, &source, d.line, &d.idents(), &index, &opts);
        sliced.push((d, s));
    }

    let errors = sliced.len();
    let tasks = prompt::group_by_item(sliced);
    eprintln!("{errors} erro(s) em {} pedido(s)", tasks.len());

    let mut sent = SentContext::default();
    for (i, task) in tasks.iter().enumerate() {
        let text = prompt::build_prompt(task, &mut sent);
        println!("### pedido {} (~{} tokens)\n{text}\n", i + 1, prompt::estimate_tokens(&text));
    }
    Ok(())
}
