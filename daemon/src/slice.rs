//! Passo 2 do agente: recortar só o código que o erro precisa.
//!
//! Com `syn` (e `proc-macro2` com `span-locations`) acha o item mais interno
//! que contém a linha do erro: função, método, struct, bloco `impl` etc. Junto
//! vão só as assinaturas (sem corpo) dos tipos e funções que esse item cita,
//! tiradas do mesmo arquivo e dos outros arquivos do crate.
//!
//! Se o arquivo não compila no parser, ou a linha não cai num item com nome
//! (um `use`, por exemplo), o recorte vira uma janela de ±N linhas.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};

use proc_macro2::{LineColumn, Span, TokenStream, TokenTree};
use serde::Serialize;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Attribute, ImplItem, Item, TraitItem, Type};

/// Limites do recorte.
#[derive(Debug, Clone, Copy)]
pub struct SliceOptions {
    /// Máximo de linhas entre item e assinaturas. Um item maior que isso vira
    /// uma janela de `max_context_lines / 2` linhas em volta do erro.
    pub max_context_lines: usize,
    /// Raio da janela quando o parse falha ou a linha não está num item.
    pub fallback_radius: usize,
}

impl Default for SliceOptions {
    fn default() -> Self {
        Self { max_context_lines: 120, fallback_radius: 20 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SliceKind {
    /// Um item inteiro do `syn` (função, método, struct, impl...).
    Item,
    /// Linhas em volta do erro.
    Window,
}

/// O recorte que vai ao prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Slice {
    pub file: PathBuf,
    pub kind: SliceKind,
    /// `soma`, `Contador::inc`, `<Contador as Display>::fmt`, `impl Contador`,
    /// `tests::soma_funciona`; numa janela, `lines:A-B`.
    pub item_name: String,
    /// Linhas do recorte, a partir de 1, inclusivas.
    pub start_line: usize,
    pub end_line: usize,
    /// Bytes do recorte no arquivo (para substituir o item depois).
    pub byte_range: Range<usize>,
    /// Texto exato de `byte_range`.
    pub code: String,
    /// Assinaturas citadas pelo item, sem corpo, já no limite de linhas.
    pub signatures: Vec<String>,
}

impl Slice {
    pub fn line_count(&self) -> usize {
        self.end_line - self.start_line + 1
    }
}

/// Recorta `source` (o conteúdo de `file`) em volta de `line`.
///
/// `hints` são identificadores citados no erro ([`crate::diagnose::Diagnostic::idents`]);
/// as assinaturas deles entram primeiro. `others` traz as assinaturas dos
/// outros arquivos do crate; entradas de `file` nele são ignoradas, porque
/// este arquivo é lido de novo aqui.
pub fn slice_source(
    file: &Path,
    source: &str,
    line: usize,
    hints: &[String],
    others: &SignatureIndex,
    opts: &SliceOptions,
) -> Slice {
    let slice = slice_inner(file, source, line, hints, others, opts);
    // Os spans do proc-macro2 ficam num mapa por thread que só cresce; num
    // daemon de longa duração isso vazaria memória. Nada aqui guarda spans.
    proc_macro2::extra::invalidate_current_thread_spans();
    slice
}

fn slice_inner(
    file: &Path,
    source: &str,
    line: usize,
    hints: &[String],
    others: &SignatureIndex,
    opts: &SliceOptions,
) -> Slice {
    let li = LineIndex::new(source);
    let hints: BTreeSet<String> = hints.iter().cloned().collect();
    let other_entries = || others.entries.iter().filter(|e| e.file != file);

    let Ok(ast) = syn::parse_file(source) else {
        let mut slice = window(file, source, &li, line, opts.fallback_radius);
        let refs = Refs::from_words(&slice.code);
        let budget = opts.max_context_lines.saturating_sub(slice.line_count());
        slice.signatures = select(other_entries(), &refs, &hints, budget);
        return slice;
    };

    let mut local = Vec::new();
    index_items(&ast.items, file, source, &li, &mut local);

    let mut named = Vec::new();
    walk(&ast.items, "", source, &li, &mut named);
    let (mut slice, refs) = match find_item(&named, line, &li) {
        Some(f) => {
            let (start, end) = (f.span.start(), f.span.end());
            if end.line - start.line + 1 > opts.max_context_lines {
                let s = window(file, source, &li, line, opts.max_context_lines / 2);
                let refs = Refs::from_words(&s.code);
                (s, refs)
            } else {
                let range = li.expand_to_lines(li.offset(start)..li.offset(end));
                let s = Slice {
                    file: file.to_path_buf(),
                    kind: SliceKind::Item,
                    item_name: f.name.clone(),
                    start_line: start.line,
                    end_line: end.line,
                    code: source[range.clone()].to_string(),
                    byte_range: range,
                    signatures: Vec::new(),
                };
                (s, f.refs())
            }
        }
        None => {
            let s = window(file, source, &li, line, opts.fallback_radius);
            let refs = Refs::from_words(&s.code);
            (s, refs)
        }
    };

    // O próprio item (e o que está dentro dele) não entra como contexto.
    let inside = slice.byte_range.clone();
    let local = local
        .iter()
        .filter(|e| !(e.range.start >= inside.start && e.range.end <= inside.end));
    let budget = opts.max_context_lines.saturating_sub(slice.line_count());
    slice.signatures = select(local.chain(other_entries()), &refs, &hints, budget);
    slice
}

fn window(file: &Path, source: &str, li: &LineIndex, line: usize, radius: usize) -> Slice {
    let total = li.line_count();
    let line = line.clamp(1, total);
    let a = line.saturating_sub(radius).max(1);
    let b = (line + radius).min(total);
    let range = li.line_start(a)..li.line_end(b);
    Slice {
        file: file.to_path_buf(),
        kind: SliceKind::Window,
        item_name: format!("lines:{a}-{b}"),
        start_line: a,
        end_line: b,
        code: source[range.clone()].to_string(),
        byte_range: range,
        signatures: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Itens com nome

/// Um item do arquivo com o nome usado no recorte e no formato da resposta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedItem {
    pub name: String,
    /// Bytes do item, estendidos até o começo/fim das linhas (como no recorte).
    pub byte_range: Range<usize>,
    pub start_line: usize,
    pub end_line: usize,
}

/// Todos os itens com nome de `source`, incluindo métodos e itens de módulos
/// internos. `None` se o arquivo não passa no parser.
pub fn named_items(source: &str) -> Option<Vec<NamedItem>> {
    let result = syn::parse_file(source).ok().map(|ast| {
        let li = LineIndex::new(source);
        let mut named = Vec::new();
        walk(&ast.items, "", source, &li, &mut named);
        named
            .into_iter()
            .map(|n| NamedItem {
                name: n.name,
                byte_range: li.expand_to_lines(li.offset(n.span.start())..li.offset(n.span.end())),
                start_line: n.span.start().line,
                end_line: n.span.end().line,
            })
            .collect()
    });
    proc_macro2::extra::invalidate_current_thread_spans();
    result
}

#[derive(Clone, Copy)]
enum Node<'a> {
    Item(&'a Item),
    ImplFn(&'a syn::ImplItemFn),
    ImplConst(&'a syn::ImplItemConst),
    ImplType(&'a syn::ImplItemType),
    TraitFn(&'a syn::TraitItemFn),
}

struct Named<'a> {
    name: String,
    span: Span,
    /// Tipo (ou trait) a que `Self` se refere dentro do item.
    owner: Option<String>,
    node: Node<'a>,
}

impl Named<'_> {
    fn refs(&self) -> Refs {
        let mut refs = Refs::default();
        match self.node {
            Node::Item(i) => refs.visit_item(i),
            Node::ImplFn(f) => refs.visit_impl_item_fn(f),
            Node::ImplConst(c) => refs.visit_impl_item_const(c),
            Node::ImplType(t) => refs.visit_impl_item_type(t),
            Node::TraitFn(f) => refs.visit_trait_item_fn(f),
        }
        if let Some(owner) = &self.owner {
            if refs.idents.contains("Self") {
                refs.idents.insert(owner.clone());
            }
        }
        refs
    }
}

fn contains(span: Span, line: usize) -> bool {
    span.start().line <= line && line <= span.end().line
}

fn item_ident(item: &Item) -> Option<&syn::Ident> {
    match item {
        Item::Fn(f) => Some(&f.sig.ident),
        Item::Struct(s) => Some(&s.ident),
        Item::Enum(e) => Some(&e.ident),
        Item::Union(u) => Some(&u.ident),
        Item::Type(t) => Some(&t.ident),
        Item::Const(c) => Some(&c.ident),
        Item::Static(s) => Some(&s.ident),
        Item::TraitAlias(t) => Some(&t.ident),
        Item::Trait(t) => Some(&t.ident),
        Item::Macro(m) => m.ident.as_ref(),
        _ => None,
    }
}

/// Lista os itens com nome: `soma`, `Contador::inc`, `<Contador as Display>::fmt`,
/// `impl Contador`, `impl Display for Contador`, `Forma::area`, `tests::f`.
fn walk<'a>(items: &'a [Item], prefix: &str, src: &str, li: &LineIndex, out: &mut Vec<Named<'a>>) {
    for item in items {
        match item {
            Item::Mod(m) => {
                if let Some((_, inner)) = &m.content {
                    walk(inner, &format!("{prefix}{}::", m.ident), src, li, out);
                }
            }
            Item::Impl(imp) => {
                let owner = type_name(&imp.self_ty, src, li);
                let trait_name = imp.trait_.as_ref().map(|(_, path, _)| last_segment(path));
                let (qualified, header) = match &trait_name {
                    Some(t) => (format!("<{owner} as {t}>"), format!("impl {t} for {owner}")),
                    None => (owner.clone(), format!("impl {owner}")),
                };
                out.push(Named {
                    name: format!("{prefix}{header}"),
                    span: item.span(),
                    owner: Some(owner.clone()),
                    node: Node::Item(item),
                });
                for ii in &imp.items {
                    let (ident, node) = match ii {
                        ImplItem::Fn(f) => (&f.sig.ident, Node::ImplFn(f)),
                        ImplItem::Const(c) => (&c.ident, Node::ImplConst(c)),
                        ImplItem::Type(t) => (&t.ident, Node::ImplType(t)),
                        _ => continue,
                    };
                    out.push(Named {
                        name: format!("{prefix}{qualified}::{ident}"),
                        span: ii.span(),
                        owner: Some(owner.clone()),
                        node,
                    });
                }
            }
            _ => {
                let Some(ident) = item_ident(item) else { continue };
                let owner = matches!(item, Item::Trait(_)).then(|| ident.to_string());
                out.push(Named {
                    name: format!("{prefix}{ident}"),
                    span: item.span(),
                    owner: owner.clone(),
                    node: Node::Item(item),
                });
                if let Item::Trait(t) = item {
                    for ti in &t.items {
                        if let TraitItem::Fn(f) = ti {
                            out.push(Named {
                                name: format!("{prefix}{ident}::{}", f.sig.ident),
                                span: ti.span(),
                                owner: owner.clone(),
                                node: Node::TraitFn(f),
                            });
                        }
                    }
                }
            }
        }
    }
}

/// O item mais interno que contém a linha.
fn find_item<'n, 'a>(named: &'n [Named<'a>], line: usize, li: &LineIndex) -> Option<&'n Named<'a>> {
    named
        .iter()
        .filter(|n| contains(n.span, line))
        .min_by_key(|n| li.offset(n.span.end()) - li.offset(n.span.start()))
}

fn type_name(ty: &Type, src: &str, li: &LineIndex) -> String {
    if let Type::Path(p) = ty {
        if let Some(seg) = p.path.segments.last() {
            return seg.ident.to_string();
        }
    }
    let span = ty.span();
    collapse_ws(&src[li.offset(span.start())..li.offset(span.end())])
}

fn last_segment(path: &syn::Path) -> String {
    path.segments.last().map(|s| s.ident.to_string()).unwrap_or_default()
}

fn collapse_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ---------------------------------------------------------------------------
// O que o item cita

#[derive(Debug, Default)]
struct Refs {
    /// Nomes em caminhos: tipos, funções, `Tipo::assoc`, macros.
    idents: BTreeSet<String>,
    /// Nomes chamados como método (`x.nome(...)`).
    methods: BTreeSet<String>,
}

impl Refs {
    /// Tokens soltos: corpo de macros (`println!("{}", f(x))`).
    fn scan_tokens(&mut self, tokens: TokenStream) {
        let mut after_dot = false;
        for tt in tokens {
            match tt {
                TokenTree::Ident(i) => {
                    let name = i.to_string();
                    if after_dot {
                        self.methods.insert(name);
                    } else {
                        self.idents.insert(name);
                    }
                    after_dot = false;
                }
                TokenTree::Punct(p) => after_dot = p.as_char() == '.',
                TokenTree::Group(g) => {
                    self.scan_tokens(g.stream());
                    after_dot = false;
                }
                TokenTree::Literal(_) => after_dot = false,
            }
        }
    }

    /// Texto que talvez não compile (janela): toda palavra conta como nome, e
    /// a que vem depois de `.` também como método.
    fn from_words(text: &str) -> Self {
        let mut refs = Self::default();
        let mut word = String::new();
        let mut prev = ' ';
        let mut word_after_dot = false;
        for c in text.chars().chain(std::iter::once(' ')) {
            if c.is_alphanumeric() || c == '_' {
                if word.is_empty() {
                    word_after_dot = prev == '.';
                }
                word.push(c);
            } else if !word.is_empty() {
                if word.starts_with(|c: char| c.is_alphabetic() || c == '_') {
                    if word_after_dot {
                        refs.methods.insert(word.clone());
                    }
                    refs.idents.insert(std::mem::take(&mut word));
                }
                word.clear();
            }
            prev = c;
        }
        refs
    }
}

impl<'ast> Visit<'ast> for Refs {
    fn visit_path_segment(&mut self, seg: &'ast syn::PathSegment) {
        self.idents.insert(seg.ident.to_string());
        visit::visit_path_segment(self, seg);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        self.methods.insert(call.method.to_string());
        visit::visit_expr_method_call(self, call);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        self.scan_tokens(mac.tokens.clone());
        visit::visit_macro(self, mac);
    }
}

// ---------------------------------------------------------------------------
// Índice de assinaturas

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum EntryKind {
    Type,
    Fn,
    Method,
}

#[derive(Debug, Clone)]
struct SigEntry {
    name: String,
    kind: EntryKind,
    /// Tipo dono de um método (`Contador` em `impl Contador`).
    owner: Option<String>,
    /// Cabeçalho do `impl` em que o método é mostrado.
    group: Option<String>,
    text: String,
    file: PathBuf,
    /// Bytes do item de origem, para não repetir o próprio item no contexto.
    range: Range<usize>,
}

/// Assinaturas (sem corpo) dos itens de um ou mais arquivos.
#[derive(Debug, Clone, Default)]
pub struct SignatureIndex {
    entries: Vec<SigEntry>,
}

/// Arquivos maiores que isso não entram no índice.
const MAX_INDEX_FILE_BYTES: u64 = 512 * 1024;
/// No máximo tantos arquivos por crate.
const MAX_INDEX_FILES: usize = 500;

impl SignatureIndex {
    /// Adiciona as assinaturas de um arquivo. Se ele não passar no parser,
    /// fica de fora e devolve `false`.
    pub fn add_file(&mut self, file: &Path, source: &str) -> bool {
        let ok = match syn::parse_file(source) {
            Ok(ast) => {
                let li = LineIndex::new(source);
                index_items(&ast.items, file, source, &li, &mut self.entries);
                true
            }
            Err(_) => false,
        };
        proc_macro2::extra::invalidate_current_thread_spans();
        ok
    }

    /// Índice dos `.rs` em `src/` do crate de `file` (o diretório com
    /// `Cargo.toml` mais próximo, sem sair de `root`). Caminhos ficam relativos
    /// a `root`, como o cargo os informa.
    pub fn for_crate_of(root: &Path, file: &Path) -> Self {
        let mut index = Self::default();
        let abs = if file.is_absolute() { file.to_path_buf() } else { root.join(file) };
        let Some(crate_dir) = abs
            .ancestors()
            .skip(1)
            .take_while(|d| d.starts_with(root))
            .find(|d| d.join("Cargo.toml").is_file())
        else {
            return index;
        };

        let mut files = Vec::new();
        collect_rs_files(&crate_dir.join("src"), &mut files);
        files.sort();
        for path in files.into_iter().take(MAX_INDEX_FILES) {
            if let Ok(source) = fs::read_to_string(&path) {
                let rel = path.strip_prefix(root).unwrap_or(&path);
                index.add_file(rel, &source);
            }
        }
        index
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = fs::read_dir(dir) else { return };
    for entry in read.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        let path = entry.path();
        if ft.is_dir() {
            collect_rs_files(&path, out);
        } else if ft.is_file()
            && path.extension().is_some_and(|e| e == "rs")
            && entry.metadata().is_ok_and(|m| m.len() <= MAX_INDEX_FILE_BYTES)
        {
            out.push(path);
        }
    }
}

fn index_items(items: &[Item], file: &Path, src: &str, li: &LineIndex, out: &mut Vec<SigEntry>) {
    for item in items {
        let span = item.span();
        let range = li.offset(span.start())..li.offset(span.end());
        let mut push = |name: String, kind: EntryKind, text: String| {
            out.push(SigEntry {
                name,
                kind,
                owner: None,
                group: None,
                text,
                file: file.to_path_buf(),
                range: range.clone(),
            });
        };

        match item {
            Item::Fn(f) => {
                let text = signature(src, li, &f.attrs, span, f.block.brace_token.span.open());
                push(f.sig.ident.to_string(), EntryKind::Fn, text);
            }
            Item::Struct(s) => push(s.ident.to_string(), EntryKind::Type, whole(src, li, &s.attrs, span)),
            Item::Enum(e) => push(e.ident.to_string(), EntryKind::Type, whole(src, li, &e.attrs, span)),
            Item::Union(u) => push(u.ident.to_string(), EntryKind::Type, whole(src, li, &u.attrs, span)),
            Item::Type(t) => push(t.ident.to_string(), EntryKind::Type, whole(src, li, &t.attrs, span)),
            Item::Const(c) => {
                let text = signature(src, li, &c.attrs, span, c.eq_token.span);
                push(c.ident.to_string(), EntryKind::Type, text);
            }
            Item::Static(s) => {
                let text = signature(src, li, &s.attrs, span, s.eq_token.span);
                push(s.ident.to_string(), EntryKind::Type, text);
            }
            Item::Trait(t) => {
                let header = between(src, li, &t.attrs, span, t.brace_token.span.open());
                let members: Vec<String> = t
                    .items
                    .iter()
                    .map(|ti| match ti {
                        TraitItem::Fn(f) => match &f.default {
                            Some(body) => signature(src, li, &f.attrs, ti.span(), body.brace_token.span.open()),
                            None => whole(src, li, &f.attrs, ti.span()),
                        },
                        TraitItem::Const(c) => whole(src, li, &c.attrs, ti.span()),
                        TraitItem::Type(t) => whole(src, li, &t.attrs, ti.span()),
                        _ => String::new(),
                    })
                    .filter(|m| !m.is_empty())
                    .collect();
                let text = format!("{header} {{\n{}}}", indent_members(&members));
                push(t.ident.to_string(), EntryKind::Type, text);
            }
            Item::Impl(imp) => {
                let owner = type_name(&imp.self_ty, src, li);
                let header = collapse_ws(&between(src, li, &imp.attrs, span, imp.brace_token.span.open()));
                for ii in &imp.items {
                    if let ImplItem::Fn(f) = ii {
                        let s = ii.span();
                        out.push(SigEntry {
                            name: f.sig.ident.to_string(),
                            kind: EntryKind::Method,
                            owner: Some(owner.clone()),
                            group: Some(header.clone()),
                            text: signature(src, li, &f.attrs, s, f.block.brace_token.span.open()),
                            file: file.to_path_buf(),
                            range: li.offset(s.start())..li.offset(s.end()),
                        });
                    }
                }
            }
            Item::Mod(m) => {
                if let Some((_, inner)) = &m.content {
                    index_items(inner, file, src, li, out);
                }
            }
            _ => {}
        }
    }
}

/// Início do item depois dos atributos e comentários de documentação.
fn after_attrs(src: &str, li: &LineIndex, attrs: &[Attribute], item: Span) -> usize {
    match attrs.last() {
        None => li.offset(item.start()),
        Some(last) => skip_trivia(src, li.offset(last.span().end())),
    }
}

/// Texto do item, sem atributos, até `stop` (exclusive), terminado em `;`.
fn signature(src: &str, li: &LineIndex, attrs: &[Attribute], item: Span, stop: Span) -> String {
    format!("{};", between(src, li, attrs, item, stop))
}

fn between(src: &str, li: &LineIndex, attrs: &[Attribute], item: Span, stop: Span) -> String {
    let start = after_attrs(src, li, attrs, item);
    let end = li.offset(stop.start()).max(start);
    src[start..end].trim_end().to_string()
}

/// Item inteiro, sem atributos externos e sem linhas que são só comentário.
fn whole(src: &str, li: &LineIndex, attrs: &[Attribute], item: Span) -> String {
    let start = after_attrs(src, li, attrs, item);
    let end = li.offset(item.end()).max(start);
    src[start..end]
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn indent_members(members: &[String]) -> String {
    members.iter().map(|m| format!("    {m}\n")).collect()
}

/// Pula espaços e comentários a partir de `pos`.
fn skip_trivia(src: &str, mut pos: usize) -> usize {
    loop {
        let rest = &src[pos..];
        let trimmed = rest.trim_start();
        pos += rest.len() - trimmed.len();
        if trimmed.starts_with("//") {
            pos += trimmed.find('\n').unwrap_or(trimmed.len());
        } else if trimmed.starts_with("/*") {
            pos += trimmed.find("*/").map_or(trimmed.len(), |i| i + 2);
        } else {
            return pos;
        }
    }
}

/// Quantas definições com o mesmo nome podem entrar (evita que `x.new()`
/// traga todos os `new` do crate).
const MAX_PER_NAME: usize = 3;

fn select<'a>(
    entries: impl Iterator<Item = &'a SigEntry>,
    refs: &Refs,
    hints: &BTreeSet<String>,
    budget: usize,
) -> Vec<String> {
    let mentioned = |name: &str| refs.idents.contains(name) || hints.contains(name);
    let mut matches: Vec<(bool, &SigEntry)> = entries
        .filter_map(|e| {
            let hinted = hints.contains(&e.name);
            let hit = match e.kind {
                EntryKind::Type | EntryKind::Fn => mentioned(&e.name),
                EntryKind::Method => {
                    refs.methods.contains(&e.name)
                        || hinted
                        || (refs.idents.contains(&e.name)
                            && e.owner.as_deref().is_some_and(|o| mentioned(o)))
                }
            };
            hit.then_some((hinted, e))
        })
        .collect();
    // Citados no erro primeiro; depois tipos, funções, métodos. Estável.
    matches.sort_by_key(|(hinted, e)| (!hinted, e.kind));

    let mut per_name: HashMap<&str, usize> = HashMap::new();
    let mut seen_text = HashSet::new();
    let mut used = 0;
    let mut out: Vec<String> = Vec::new();
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();

    for (_, e) in matches {
        let count = per_name.entry(&e.name).or_default();
        if *count >= MAX_PER_NAME || !seen_text.insert((&e.group, &e.text)) {
            continue;
        }
        let group_idx = e.group.as_ref().map(|g| groups.iter().position(|(h, _)| h == g));
        let cost = e.text.lines().count() + if matches!(group_idx, Some(None)) { 2 } else { 0 };
        if used + cost > budget {
            continue;
        }
        used += cost;
        *count += 1;
        match (&e.group, group_idx) {
            (Some(_), Some(Some(i))) => groups[i].1.push(e.text.clone()),
            (Some(g), _) => groups.push((g.clone(), vec![e.text.clone()])),
            (None, _) => out.push(e.text.clone()),
        }
    }

    out.extend(
        groups
            .into_iter()
            .map(|(header, members)| format!("{header} {{\n{}}}", indent_members(&members))),
    );
    out
}

// ---------------------------------------------------------------------------
// Linhas e colunas -> bytes

struct LineIndex<'a> {
    src: &'a str,
    /// Byte em que cada linha começa.
    starts: Vec<usize>,
}

impl<'a> LineIndex<'a> {
    fn new(src: &'a str) -> Self {
        let mut starts = vec![0];
        starts.extend(src.match_indices('\n').map(|(i, _)| i + 1));
        Self { src, starts }
    }

    fn line_count(&self) -> usize {
        // Um '\n' final não abre uma linha nova.
        let n = self.starts.len();
        if n > 1 && self.starts[n - 1] == self.src.len() { n - 1 } else { n }
    }

    fn line_start(&self, line: usize) -> usize {
        self.starts.get(line.saturating_sub(1)).copied().unwrap_or(self.src.len())
    }

    /// Fim da linha, sem `\n` nem `\r`.
    fn line_end(&self, line: usize) -> usize {
        let end = self.starts.get(line).map_or(self.src.len(), |next| next - 1);
        let start = self.line_start(line);
        if end > start && self.src.as_bytes()[end - 1] == b'\r' { end - 1 } else { end }
    }

    /// `LineColumn` do proc-macro2: linha a partir de 1, coluna em caracteres a partir de 0.
    fn offset(&self, lc: LineColumn) -> usize {
        let start = self.line_start(lc.line);
        let text = &self.src[start..self.line_end(lc.line)];
        start + text.char_indices().nth(lc.column).map_or(text.len(), |(i, _)| i)
    }

    /// Estende o intervalo até o começo e o fim das linhas, se só houver
    /// espaço em branco no caminho (mantém a indentação do item).
    fn expand_to_lines(&self, range: Range<usize>) -> Range<usize> {
        let line_of = |pos: usize| self.starts.partition_point(|&s| s <= pos);
        let first = self.line_start(line_of(range.start));
        let last = self.line_end(line_of(range.end.saturating_sub(1).max(range.start)));
        let start = if self.src[first..range.start].trim().is_empty() { first } else { range.start };
        let end = if range.end <= last && self.src[range.end..last].trim().is_empty() { last } else { range.end };
        start..end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = r#"use std::fmt;

/// Um contador simples.
#[derive(Debug, Default)]
pub struct Contador {
    /// valor atual
    pub valor: u32,
}

pub struct NaoUsado;

pub const LIMITE: u32 = 10;

impl Contador {
    pub fn novo() -> Self {
        Self::default()
    }

    pub fn inc(&mut self) {
        if self.valor < LIMITE {
            self.valor += passo();
        }
    }
}

impl fmt::Display for Contador {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", self.valor)
    }
}

fn passo() -> u32 {
    1
}

pub fn usa(c: &mut Contador) -> String {
    c.inc();
    let x: i32 = "erro";
    format!("{}", c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soma_funciona() {
        let mut c = Contador::novo();
        c.inc();
        assert_eq!(c.valor, 1);
    }
}
"#;

    fn line_of(needle: &str) -> usize {
        SRC.lines().position(|l| l.contains(needle)).expect(needle) + 1
    }

    fn slice_at(needle: &str) -> Slice {
        slice_source(
            Path::new("src/lib.rs"),
            SRC,
            line_of(needle),
            &[],
            &SignatureIndex::default(),
            &SliceOptions::default(),
        )
    }

    #[test]
    fn free_function_with_signatures_of_what_it_uses() {
        let s = slice_at("let x: i32");
        assert_eq!(s.kind, SliceKind::Item);
        assert_eq!(s.item_name, "usa");
        assert_eq!((s.start_line, s.end_line), (line_of("pub fn usa"), line_of("pub fn usa") + 4));
        assert!(s.code.starts_with("pub fn usa(c: &mut Contador) -> String {"));
        assert!(s.code.ends_with("format!(\"{}\", c)\n}"));
        assert_eq!(&SRC[s.byte_range.clone()], s.code);
        assert_eq!(
            s.signatures,
            [
                "pub struct Contador {\n    pub valor: u32,\n}",
                "impl Contador {\n    pub fn inc(&mut self);\n}",
            ]
        );
    }

    #[test]
    fn method_in_impl_keeps_indentation_and_maps_self() {
        let s = slice_at("self.valor += passo()");
        assert_eq!(s.item_name, "Contador::inc");
        assert!(s.code.starts_with("    pub fn inc(&mut self) {"), "{:?}", s.code);
        assert!(s.code.ends_with("    }"));
        // `&mut self` é `&mut Self` no syn: a struct dona entra (útil para
        // `self.valor`), mas não o próprio `inc` nem itens sem uso.
        assert_eq!(
            s.signatures,
            [
                "pub struct Contador {\n    pub valor: u32,\n}",
                "pub const LIMITE: u32;",
                "fn passo() -> u32;",
            ]
        );

        let s = slice_at("Self::default()");
        assert_eq!(s.item_name, "Contador::novo");
        assert_eq!(s.signatures, ["pub struct Contador {\n    pub valor: u32,\n}"]);
    }

    #[test]
    fn trait_impl_method_is_qualified() {
        let s = slice_at("write!(f");
        assert_eq!(s.item_name, "<Contador as Display>::fmt");
    }

    #[test]
    fn impl_header_line_selects_whole_impl_block() {
        let s = slice_at("impl fmt::Display for Contador");
        assert_eq!(s.item_name, "impl Display for Contador");
        assert!(s.code.trim_end().ends_with('}'));
        assert_eq!(s.end_line, line_of("impl fmt::Display") + 4);
    }

    #[test]
    fn item_range_includes_doc_comments_and_attributes() {
        let s = slice_at("pub valor: u32");
        assert_eq!(s.item_name, "Contador");
        assert_eq!(s.start_line, line_of("/// Um contador simples."));
        assert!(s.code.starts_with("/// Um contador simples.\n#[derive(Debug, Default)]\npub struct Contador {"));
    }

    #[test]
    fn nested_module_function_gets_path_and_macro_refs() {
        let s = slice_at("assert_eq!(c.valor, 1)");
        assert_eq!(s.item_name, "tests::soma_funciona");
        assert!(s.code.starts_with("    #[test]\n    fn soma_funciona()"));
        assert_eq!(
            s.signatures,
            [
                "pub struct Contador {\n    pub valor: u32,\n}",
                "impl Contador {\n    pub fn novo() -> Self;\n    pub fn inc(&mut self);\n}",
            ]
        );
    }

    #[test]
    fn use_line_falls_back_to_window() {
        let s = slice_at("use std::fmt;");
        assert_eq!(s.kind, SliceKind::Window);
        assert_eq!((s.start_line, s.end_line), (1, 21));
        assert_eq!(s.item_name, "lines:1-21");
        assert_eq!(&SRC[s.byte_range.clone()], s.code);
    }

    #[test]
    fn parse_failure_falls_back_to_window_of_radius() {
        let broken: String = (1..=60)
            .map(|i| if i == 30 { "fn quebrada( {\n".to_string() } else { format!("// linha {i}\n") })
            .collect();
        let s = slice_source(
            Path::new("src/x.rs"),
            &broken,
            30,
            &[],
            &SignatureIndex::default(),
            &SliceOptions::default(),
        );
        assert_eq!(s.kind, SliceKind::Window);
        assert_eq!((s.start_line, s.end_line), (10, 50));
        assert!(s.code.starts_with("// linha 10\n"));
        assert!(s.code.ends_with("// linha 50"));
    }

    #[test]
    fn window_is_clipped_at_file_edges() {
        let s = slice_source(
            Path::new("a.rs"),
            "fn a( {\n// 2\n// 3\n",
            2,
            &[],
            &SignatureIndex::default(),
            &SliceOptions::default(),
        );
        assert_eq!((s.start_line, s.end_line), (1, 3));
    }

    #[test]
    fn oversized_item_becomes_window_of_half_the_limit() {
        let body: String = (0..50).map(|i| format!("    let v{i} = {i};\n")).collect();
        let src = format!("fn enorme() {{\n{body}}}\n");
        let opts = SliceOptions { max_context_lines: 20, fallback_radius: 20 };
        let s = slice_source(Path::new("a.rs"), &src, 30, &[], &SignatureIndex::default(), &opts);
        assert_eq!(s.kind, SliceKind::Window);
        assert_eq!((s.start_line, s.end_line), (20, 40));
    }

    #[test]
    fn signatures_respect_line_budget() {
        // `usa` tem 5 linhas; com limite 8 sobram 3: cabe a struct (3), não o impl.
        let opts = SliceOptions { max_context_lines: 8, fallback_radius: 20 };
        let s = slice_source(
            Path::new("src/lib.rs"),
            SRC,
            line_of("let x: i32"),
            &[],
            &SignatureIndex::default(),
            &opts,
        );
        assert_eq!(s.signatures, ["pub struct Contador {\n    pub valor: u32,\n}"]);
    }

    #[test]
    fn hints_from_error_come_first() {
        let s = slice_source(
            Path::new("src/lib.rs"),
            SRC,
            line_of("let x: i32"),
            &["NaoUsado".to_string()],
            &SignatureIndex::default(),
            &SliceOptions::default(),
        );
        assert_eq!(s.signatures[0], "pub struct NaoUsado;");
    }

    #[test]
    fn signatures_from_other_files_and_trait_bodies_stripped() {
        let mut index = SignatureIndex::default();
        assert!(index.add_file(
            Path::new("src/forma.rs"),
            "pub trait Forma {\n    fn area(&self) -> f64;\n    fn nome(&self) -> String {\n        \"x\".into()\n    }\n}\n\npub fn escala(f: &dyn Forma, k: f64) -> f64 {\n    f.area() * k\n}\n",
        ));
        assert!(!index.add_file(Path::new("src/quebrado.rs"), "fn ("));
        // Entradas do próprio arquivo no índice são ignoradas.
        index.add_file(Path::new("src/main.rs"), "fn chama() {}\nfn fantasma() {}\n");

        let src = "fn chama(f: &dyn Forma) -> f64 {\n    escala(f, 2.0) + fantasma()\n}\n";
        let s = slice_source(Path::new("src/main.rs"), src, 2, &[], &index, &SliceOptions::default());
        assert_eq!(s.item_name, "chama");
        assert_eq!(
            s.signatures,
            [
                "pub trait Forma {\n    fn area(&self) -> f64;\n    fn nome(&self) -> String;\n}",
                "pub fn escala(f: &dyn Forma, k: f64) -> f64;",
            ]
        );
    }

    #[test]
    fn same_method_name_is_capped() {
        let mut src = String::new();
        for t in ["A", "B", "C", "D", "E"] {
            src.push_str(&format!("struct {t};\nimpl {t} {{\n    fn run(&self) {{}}\n}}\n"));
        }
        src.push_str("fn main() {\n    x.run();\n}\n");
        let line = src.lines().count() - 1;
        let s = slice_source(Path::new("a.rs"), &src, line, &[], &SignatureIndex::default(), &SliceOptions::default());
        assert_eq!(s.signatures.len(), MAX_PER_NAME);
    }

    #[test]
    fn crlf_and_unicode_columns() {
        let src = "fn ação() {\r\n    let s = \"é\"; let y: u8 = s;\r\n}\r\nfn outra() {}\r\n";
        let s = slice_source(Path::new("a.rs"), src, 2, &[], &SignatureIndex::default(), &SliceOptions::default());
        assert_eq!(s.item_name, "ação");
        assert_eq!(s.code, "fn ação() {\r\n    let s = \"é\"; let y: u8 = s;\r\n}");
    }

    #[test]
    fn index_for_crate_reads_src_relative_to_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("app/src/sub")).unwrap();
        fs::write(root.join("app/Cargo.toml"), "[package]\nname=\"app\"\n").unwrap();
        fs::write(root.join("app/src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(root.join("app/src/sub/util.rs"), "pub fn ajuda(x: u8) -> u8 { x }\n").unwrap();

        let index = SignatureIndex::for_crate_of(root, Path::new("app/src/main.rs"));
        assert_eq!(index.len(), 2);
        assert!(index
            .entries
            .iter()
            .any(|e| e.file == Path::new("app/src/sub/util.rs") && e.text == "pub fn ajuda(x: u8) -> u8;"));
    }
}
