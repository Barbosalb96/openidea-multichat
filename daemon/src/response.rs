//! Passo 5 do agente: extrair da resposta só os blocos do formato combinado.
//!
//! ```text
//! <<<ARQUIVO caminho="src/main.rs" item="main">>>
//! fn main() { ... }
//! <<<FIM>>>
//! <<<PRECISO_DE>>> a definição de `Ponto` <<<FIM>>>
//! ```
//!
//! Tudo fora dos blocos é ignorado. O texto vem do DOM do Gemini, então o
//! parser tolera cercas de markdown (```rust) dentro do bloco, aspas curvas
//! e espaços nos marcadores. Um bloco aberto sem `<<<FIM>>>` é erro (a
//! resposta foi cortada), e não um bloco pela metade aplicado no disco.

use std::fmt;

use crate::prompt::{PLACEHOLDER_CODE, PLACEHOLDER_NEED};

/// Código de um item devolvido pela IA.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileBlock {
    pub path: String,
    pub item: String,
    pub code: String,
}

/// O que a resposta pede ou entrega.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Response {
    pub files: Vec<FileBlock>,
    /// Conteúdo dos blocos `<<<PRECISO_DE>>>`.
    pub needs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseError {
    /// Nenhum bloco no formato.
    NoBlocks,
    /// Um bloco aberto que não fecha com `<<<FIM>>>`.
    Unterminated { header: String },
    /// `<<<ARQUIVO ...>>>` sem `caminho` ou sem `item`.
    MissingAttr { header: String, attr: &'static str },
    /// Bloco `ARQUIVO` sem código.
    EmptyCode { item: String },
}

impl fmt::Display for ResponseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoBlocks => write!(f, "a resposta não tem nenhum bloco <<<ARQUIVO>>> ou <<<PRECISO_DE>>>"),
            Self::Unterminated { header } => write!(f, "bloco <<<{header}>>> sem <<<FIM>>> (resposta cortada?)"),
            Self::MissingAttr { header, attr } => write!(f, "bloco <<<{header}>>> sem o atributo {attr}"),
            Self::EmptyCode { item } => write!(f, "bloco do item {item} veio sem código"),
        }
    }
}

impl std::error::Error for ResponseError {}

/// Extrai os blocos de `text`.
pub fn parse_response(text: &str) -> Result<Response, ResponseError> {
    let text = normalize_quotes(text);
    let mut out = Response::default();
    let mut rest = text.as_str();

    while let Some((header, after)) = next_marker(rest) {
        rest = after;
        let kind = header.split_whitespace().next().unwrap_or("");
        match kind {
            "ARQUIVO" | "PRECISO_DE" => {
                let (body, after_fim) = body_until_fim(rest).ok_or_else(|| ResponseError::Unterminated { header: header.clone() })?;
                rest = after_fim;
                if kind == "PRECISO_DE" {
                    let need = body.trim();
                    if !need.is_empty() && need != PLACEHOLDER_NEED {
                        out.needs.push(need.to_string());
                    }
                    continue;
                }
                let path = attr(&header, "caminho").ok_or(ResponseError::MissingAttr { header: header.clone(), attr: "caminho" })?;
                let item = attr(&header, "item").ok_or(ResponseError::MissingAttr { header: header.clone(), attr: "item" })?;
                let code = clean_code(body);
                if code.trim() == PLACEHOLDER_CODE {
                    continue; // o próprio template, lido junto com a resposta
                }
                if code.trim().is_empty() {
                    return Err(ResponseError::EmptyCode { item });
                }
                out.files.push(FileBlock { path, item, code });
            }
            // `<<<FIM>>>` solto ou marcador desconhecido: texto fora de bloco.
            _ => {}
        }
    }

    if out.files.is_empty() && out.needs.is_empty() {
        return Err(ResponseError::NoBlocks);
    }
    Ok(out)
}

/// Próximo `<<< ... >>>`: devolve o conteúdo (sem espaços nas pontas) e o
/// texto depois dele.
fn next_marker(text: &str) -> Option<(String, &str)> {
    let start = text.find("<<<")?;
    let inner_start = start + 3;
    let len = text[inner_start..].find(">>>")?;
    let header = text[inner_start..inner_start + len].trim().to_string();
    Some((header, &text[inner_start + len + 3..]))
}

/// Corpo até o próximo `<<<FIM>>>`. Outro `<<<ARQUIVO`/`<<<PRECISO_DE` antes
/// do fim significa bloco sem fechamento.
fn body_until_fim(text: &str) -> Option<(&str, &str)> {
    let mut offset = 0;
    loop {
        let rel = text[offset..].find("<<<")?;
        let at = offset + rel;
        let (header, after) = next_marker(&text[at..])?;
        match header.split_whitespace().next() {
            Some("FIM") => return Some((&text[..at], after)),
            Some("ARQUIVO" | "PRECISO_DE") => return None,
            _ => offset = at + 3,
        }
    }
}

/// `nome="valor"` ou `nome='valor'` no cabeçalho.
fn attr(header: &str, name: &str) -> Option<String> {
    let mut search = header;
    while let Some(pos) = search.find(name) {
        let before_ok = search[..pos].chars().last().is_none_or(char::is_whitespace);
        let after = search[pos + name.len()..].trim_start();
        if before_ok {
            if let Some(after_eq) = after.strip_prefix('=') {
                let after_eq = after_eq.trim_start();
                let quote = after_eq.chars().next().filter(|c| *c == '"' || *c == '\'')?;
                let value = &after_eq[1..];
                let end = value.find(quote)?;
                return Some(value[..end].to_string());
            }
        }
        search = &search[pos + name.len()..];
    }
    None
}

/// Tira linhas em branco das pontas e cercas de markdown que o Gemini põe
/// em volta do código. Mantém a indentação.
fn clean_code(body: &str) -> String {
    let mut lines: Vec<&str> = body.lines().collect();
    let blank = |l: &&str| l.trim().is_empty();
    while lines.first().is_some_and(blank) {
        lines.remove(0);
    }
    while lines.last().is_some_and(blank) {
        lines.pop();
    }
    if lines.first().is_some_and(|l| l.trim_start().starts_with("```")) {
        lines.remove(0);
        if lines.last().is_some_and(|l| l.trim() == "```") {
            lines.pop();
        }
    }
    lines.join("\n")
}

fn normalize_quotes(text: &str) -> String {
    text.replace(['\u{201C}', '\u{201D}', '\u{201E}'], "\"")
        .replace(['\u{2018}', '\u{2019}'], "'")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(path: &str, item: &str, code: &str) -> FileBlock {
        FileBlock { path: path.into(), item: item.into(), code: code.into() }
    }

    #[test]
    fn single_block_ignoring_surrounding_text() {
        let text = "Claro! Aqui está:\n<<<ARQUIVO caminho=\"src/main.rs\" item=\"main\">>>\nfn main() {\n    let d: f64 = 1.0;\n}\n<<<FIM>>>\nEspero ter ajudado.";
        let r = parse_response(text).unwrap();
        assert_eq!(r.files, [block("src/main.rs", "main", "fn main() {\n    let d: f64 = 1.0;\n}")]);
        assert!(r.needs.is_empty());
    }

    #[test]
    fn several_blocks_keep_indentation_and_qualified_names() {
        let text = "<<<ARQUIVO caminho=\"src/a.rs\" item=\"Contador::inc\">>>\n    pub fn inc(&mut self) {\n        self.v += 1;\n    }\n<<<FIM>>>\n\n<<<ARQUIVO item=\"<Contador as Display>::fmt\" caminho=\"src/a.rs\">>>\nfn fmt() {}\n<<<FIM>>>";
        let r = parse_response(text).unwrap();
        assert_eq!(r.files.len(), 2);
        assert_eq!(r.files[0].code, "    pub fn inc(&mut self) {\n        self.v += 1;\n    }");
        assert_eq!(r.files[1].item, "<Contador as Display>::fmt");
    }

    #[test]
    fn strips_markdown_fences_inside_block() {
        let text = "<<<ARQUIVO caminho=\"src/main.rs\" item=\"main\">>>\n```rust\nfn main() {}\n```\n<<<FIM>>>";
        assert_eq!(parse_response(text).unwrap().files[0].code, "fn main() {}");
    }

    #[test]
    fn tolerates_spaces_and_curly_or_single_quotes() {
        let text = "<<< ARQUIVO caminho=\u{201C}src/x.rs\u{201D} item='f' >>>\nfn f() {}\n<<< FIM >>>";
        assert_eq!(parse_response(text).unwrap().files, [block("src/x.rs", "f", "fn f() {}")]);
    }

    #[test]
    fn needs_block() {
        let r = parse_response("<<<PRECISO_DE>>> a definição de `Ponto` <<<FIM>>>").unwrap();
        assert!(r.files.is_empty());
        assert_eq!(r.needs, ["a definição de `Ponto`"]);
    }

    #[test]
    fn echoed_template_placeholders_are_skipped() {
        let echoed = "FORMATO DA RESPOSTA:\n<<<ARQUIVO caminho=\"src/main.rs\" item=\"main\">>>\n(código completo apenas do item alterado)\n<<<FIM>>>\nSe faltar contexto, responda só:\n<<<PRECISO_DE>>> o que falta <<<FIM>>>\n";
        assert_eq!(parse_response(echoed), Err(ResponseError::NoBlocks));
        let with_answer = format!("{echoed}<<<ARQUIVO caminho=\"src/main.rs\" item=\"main\">>>\nfn main() {{}}\n<<<FIM>>>");
        assert_eq!(parse_response(&with_answer).unwrap().files.len(), 1);
    }

    #[test]
    fn errors() {
        assert_eq!(parse_response("só texto, sem blocos"), Err(ResponseError::NoBlocks));
        assert!(matches!(
            parse_response("<<<ARQUIVO caminho=\"a.rs\" item=\"f\">>>\nfn f() {"),
            Err(ResponseError::Unterminated { .. })
        ));
        assert!(matches!(
            parse_response("<<<ARQUIVO caminho=\"a.rs\" item=\"f\">>>\nfn f() {\n<<<ARQUIVO caminho=\"a.rs\" item=\"g\">>>\nfn g() {}\n<<<FIM>>>"),
            Err(ResponseError::Unterminated { .. })
        ));
        assert_eq!(
            parse_response("<<<ARQUIVO caminho=\"a.rs\">>>\nfn f() {}\n<<<FIM>>>"),
            Err(ResponseError::MissingAttr { header: "ARQUIVO caminho=\"a.rs\"".into(), attr: "item" })
        );
        assert_eq!(
            parse_response("<<<ARQUIVO caminho=\"a.rs\" item=\"f\">>>\n\n<<<FIM>>>"),
            Err(ResponseError::EmptyCode { item: "f".into() })
        );
    }

    #[test]
    fn code_containing_angle_brackets_is_kept() {
        let text = "<<<ARQUIVO caminho=\"a.rs\" item=\"f\">>>\nfn f() -> Vec<Vec<u8>> { x << 3; vec![] }\n<<<FIM>>>";
        assert_eq!(parse_response(text).unwrap().files[0].code, "fn f() -> Vec<Vec<u8>> { x << 3; vec![] }");
    }

    #[test]
    fn attr_name_must_be_a_whole_word() {
        assert_eq!(attr("ARQUIVO subitem=\"x\" item=\"y\"", "item"), Some("y".into()));
    }
}
