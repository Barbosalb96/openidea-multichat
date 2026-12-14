//! `gemfix claude`: o Claude Code usando o Gemini do site. Aqui ficam só as regras de como o Claude Code é aberto
//! (variáveis de ambiente e argumentos); quem sobe o servidor e o processo é o `main`.

/// As variáveis que apontam o Claude Code para o servidor do gemfix. `base_url` sem `/v1` (o Claude Code acrescenta).
pub fn claude_env(base_url: &str, token: &str) -> Vec<(String, String)> {
    let pairs = [
        ("ANTHROPIC_BASE_URL", base_url),
        ("ANTHROPIC_AUTH_TOKEN", token),
        ("ANTHROPIC_MODEL", crate::api::MODEL_ID),
        ("ANTHROPIC_DEFAULT_SONNET_MODEL", crate::api::MODEL_ID),
        ("ANTHROPIC_DEFAULT_OPUS_MODEL", crate::api::MODEL_ID),
        // As tarefas em segundo plano (título, classificação) usam o modelo pequeno: aqui é um nome que o servidor
        // responde sozinho, sem gastar mensagem do Gemini.
        ("ANTHROPIC_DEFAULT_HAIKU_MODEL", crate::anthropic::LOCAL_MODEL_ID),
        ("ANTHROPIC_SMALL_FAST_MODEL", crate::anthropic::LOCAL_MODEL_ID),
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
        ("DISABLE_TELEMETRY", "1"),
        ("DISABLE_AUTOUPDATER", "1"),
        ("CLAUDE_CODE_ATTRIBUTION_HEADER", "0"),
        ("CLAUDE_CODE_SIMPLE_SYSTEM_PROMPT", "1"),
    ];
    pairs.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect()
}

/// Variáveis que o filho NÃO herda: com uma chave da Anthropic no ambiente, o Claude Code a usaria no lugar do token.
pub const CLAUDE_REMOVED_ENV: [&str; 1] = ["ANTHROPIC_API_KEY"];

/// Os argumentos do `claude`: nossos padrões (prompt curto e só as ferramentas que o gemfix sabe pedir) e depois os do
/// usuário, que mandam se repetirem o mesmo ajuste.
pub fn claude_args(user: &[String]) -> Vec<String> {
    let has = |names: &[&str]| user.iter().any(|a| names.iter().any(|n| a == n || a.starts_with(&format!("{n}="))));
    let mut args = Vec::new();
    if !has(&["--system-prompt", "--system-prompt-file"]) {
        args.extend(["--system-prompt".to_string(), crate::api::AGENT_PROMPT.to_string()]);
    }
    if !has(&["--tools"]) {
        args.extend(["--tools".to_string(), "Read,Write,Edit,Bash,Glob,Grep".to_string()]);
    }
    args.extend(user.iter().cloned());
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
        env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    #[test]
    fn env_aponta_para_o_servidor_e_isola_o_modelo_pequeno() {
        let env = claude_env("http://127.0.0.1:47834", "tok");
        assert_eq!(get(&env, "ANTHROPIC_BASE_URL"), Some("http://127.0.0.1:47834"));
        assert_eq!(get(&env, "ANTHROPIC_AUTH_TOKEN"), Some("tok"));
        assert_eq!(get(&env, "ANTHROPIC_MODEL"), Some("gemini-web"));
        for k in ["ANTHROPIC_DEFAULT_SONNET_MODEL", "ANTHROPIC_DEFAULT_OPUS_MODEL"] {
            assert_eq!(get(&env, k), Some("gemini-web"), "{k}");
        }
        for k in ["ANTHROPIC_DEFAULT_HAIKU_MODEL", "ANTHROPIC_SMALL_FAST_MODEL"] {
            assert_eq!(get(&env, k), Some("gemfix-local"), "{k}");
        }
        for k in ["CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "DISABLE_TELEMETRY", "DISABLE_AUTOUPDATER", "CLAUDE_CODE_SIMPLE_SYSTEM_PROMPT"] {
            assert_eq!(get(&env, k), Some("1"), "{k}");
        }
        assert_eq!(get(&env, "CLAUDE_CODE_ATTRIBUTION_HEADER"), Some("0"));
        assert_eq!(get(&env, "ANTHROPIC_API_KEY"), None);
        assert!(CLAUDE_REMOVED_ENV.contains(&"ANTHROPIC_API_KEY"));
    }

    #[test]
    fn args_trazem_prompt_curto_e_ferramentas_e_deixam_o_usuario_mandar() {
        let args = claude_args(&["-p".into(), "oi".into()]);
        let at = args.iter().position(|a| a == "--system-prompt").expect("--system-prompt");
        assert!(args[at + 1].contains("ferramentas"));
        let tools = args.iter().position(|a| a == "--tools").expect("--tools");
        assert_eq!(args[tools + 1], "Read,Write,Edit,Bash,Glob,Grep");
        assert_eq!(&args[args.len() - 2..], ["-p", "oi"]);

        let own = claude_args(&["--system-prompt".into(), "meu".into(), "--tools".into(), "Read".into()]);
        assert_eq!(own.iter().filter(|a| *a == "--system-prompt").count(), 1);
        assert_eq!(own.iter().filter(|a| *a == "--tools").count(), 1);
        let from_file = claude_args(&["--system-prompt-file".into(), "p.txt".into()]);
        assert!(!from_file.iter().any(|a| a == "--system-prompt"));
    }
}
