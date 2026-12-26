use std::collections::HashMap;
use std::sync::mpsc;

use boa_engine::{Context, Source};
use tdm_core::ExtractError;

enum JsCommand {
    EvalSnippet {
        cache_key: Option<String>,
        setup_script: String,
        call_expr: String,
        reply: tokio::sync::oneshot::Sender<Result<String, ExtractError>>,
    },
}

/// Thread-safe pure-Rust ECMAScript sandbox backed by a dedicated warm `boa_engine` thread.
///
/// Keeping `boa_engine::Context` on one OS thread avoids `!Send` constraints and reuses parsed
/// player cipher functions across multiple URL decipher requests.
#[derive(Clone)]
pub struct JsSandbox {
    tx: mpsc::Sender<JsCommand>,
}

impl Default for JsSandbox {
    fn default() -> Self {
        Self::new()
    }
}

impl JsSandbox {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<JsCommand>();
        std::thread::Builder::new()
            .name("tdm-boa-sandbox".to_string())
            .spawn(move || {
                let mut cache: HashMap<String, Context> = HashMap::new();
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        JsCommand::EvalSnippet {
                            cache_key,
                            setup_script,
                            call_expr,
                            reply,
                        } => {
                            let res = run_in_worker(
                                &mut cache,
                                cache_key.as_deref(),
                                &setup_script,
                                &call_expr,
                            );
                            let _ = reply.send(res);
                        }
                    }
                }
            })
            .expect("spawn tdm-boa-sandbox thread");
        Self { tx }
    }

    /// Evaluates `setup_script` (cached under `cache_key` if provided) and returns `call_expr` as string.
    /// Enforces a wall-clock timeout so pathological scripts cannot hang extraction indefinitely.
    pub async fn eval_string(
        &self,
        cache_key: Option<String>,
        setup_script: String,
        call_expr: String,
    ) -> Result<String, ExtractError> {
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        self.tx
            .send(JsCommand::EvalSnippet {
                cache_key,
                setup_script,
                call_expr,
                reply: reply_tx,
            })
            .map_err(|_| ExtractError::JsSandbox("JS sandbox worker stopped".to_string()))?;

        tokio::time::timeout(std::time::Duration::from_secs(5), reply_rx)
            .await
            .map_err(|_| ExtractError::JsSandbox("JS sandbox evaluation timed out (>5s)".to_string()))?
            .map_err(|_| ExtractError::JsSandbox("JS sandbox dropped reply".to_string()))?
    }
}

fn new_limited_context() -> Context {
    let mut ctx = Context::default();
    let limits = ctx.runtime_limits_mut();
    limits.set_loop_iteration_limit(500_000);
    limits.set_recursion_limit(256);
    limits.set_stack_size_limit(2048);
    ctx
}

fn run_in_worker(
    cache: &mut HashMap<String, Context>,
    cache_key: Option<&str>,
    setup_script: &str,
    call_expr: &str,
) -> Result<String, ExtractError> {
    if let Some(key) = cache_key {
        if !cache.contains_key(key) {
            if cache.len() >= 16 {
                cache.clear();
            }
            let mut ctx = new_limited_context();
            ctx.eval(Source::from_bytes(setup_script))
                .map_err(|e| ExtractError::JsSandbox(format!("setup eval error: {e}")))?;
            cache.insert(key.to_string(), ctx);
        }
        let ctx = cache.get_mut(key).unwrap();
        let val = ctx
            .eval(Source::from_bytes(call_expr))
            .map_err(|e| ExtractError::JsSandbox(format!("call eval error: {e}")))?;
        let s = val
            .to_string(ctx)
            .map_err(|e| ExtractError::JsSandbox(format!("stringify result: {e}")))?;
        Ok(s.to_std_string_escaped())
    } else {
        let mut ctx = new_limited_context();
        if !setup_script.trim().is_empty() {
            ctx.eval(Source::from_bytes(setup_script))
                .map_err(|e| ExtractError::JsSandbox(format!("setup eval error: {e}")))?;
        }
        let val = ctx
            .eval(Source::from_bytes(call_expr))
            .map_err(|e| ExtractError::JsSandbox(format!("call eval error: {e}")))?;
        let s = val
            .to_string(&mut ctx)
            .map_err(|e| ExtractError::JsSandbox(format!("stringify result: {e}")))?;
        Ok(s.to_std_string_escaped())
    }
}

/// Extracts a brace-balanced JavaScript block starting at `start_idx` (opening `{`).
pub fn extract_balanced_braces(src: &str, open_brace_idx: usize) -> Option<&str> {
    let bytes = src.as_bytes();
    if *bytes.get(open_brace_idx)? != b'{' {
        return None;
    }

    let mut depth = 0usize;
    let mut i = open_brace_idx;
    let mut in_single = false;
    let mut in_double = false;
    let mut in_template = false;
    let mut escape = false;

    while i < bytes.len() {
        let b = bytes[i];
        if escape {
            escape = false;
            i += 1;
            continue;
        }
        if b == b'\\' && (in_single || in_double || in_template) {
            escape = true;
            i += 1;
            continue;
        }
        if !in_double && !in_template && b == b'\'' {
            in_single = !in_single;
        } else if !in_single && !in_template && b == b'"' {
            in_double = !in_double;
        } else if !in_single && !in_double && b == b'`' {
            in_template = !in_template;
        } else if !in_single && !in_double && !in_template {
            if b == b'{' {
                depth += 1;
            } else if b == b'}' {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&src[open_brace_idx..=i]);
                }
            }
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn boa_sandbox_evaluates_and_caches_cipher_function() {
        let sandbox = JsSandbox::new();
        let setup = r#"
            var helper = {
                rev: function(a) { return a.reverse(); },
                swap: function(a, b) { var c = a[0]; a[0] = a[b % a.length]; a[b % a.length] = c; }
            };
            function decodeSig(s) {
                var a = s.split("");
                helper.swap(a, 2);
                helper.rev(a);
                return a.join("");
            }
        "#
        .to_string();

        let res1 = sandbox
            .eval_string(
                Some("player-v1".to_string()),
                setup.clone(),
                r#"decodeSig("abcd")"#.to_string(),
            )
            .await
            .unwrap();
        assert_eq!(res1, "dabc");

        // Second call uses cached Context even with empty setup.
        let res2 = sandbox
            .eval_string(
                Some("player-v1".to_string()),
                String::new(),
                r#"decodeSig("1234")"#.to_string(),
            )
            .await
            .unwrap();
        assert_eq!(res2, "4123");
    }

    #[tokio::test]
    async fn boa_sandbox_blocks_infinite_loops() {
        let sandbox = JsSandbox::new();
        let err = sandbox
            .eval_string(None, String::new(), "while(true){}".to_string())
            .await
            .unwrap_err();
        assert!(matches!(err, ExtractError::JsSandbox(_)));
    }
}
