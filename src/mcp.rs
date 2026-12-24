//! Serveur MCP minimal sur stdio (JSON-RPC, une requête par ligne) — repris de
//! `locaryn-morph-kit`, le reste de la caisse (Laya) ne servant pas ici.

use serde_json::{json, Value};
use std::collections::VecDeque;
use std::future::Future;
use std::io::Write;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader, Lines};

/// Contenu texte d'une réponse d'outil.
pub fn text_content(value: &Value) -> Value {
    let texte = serde_json::to_string(value).unwrap_or_else(|_| "{}".into());
    json!({ "content": [{ "type": "text", "text": texte }] })
}

/// Déclaration d'un outil MCP.
pub fn tool(name: &str, description: &str, props: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object", "properties": props, "required": required }
    })
}

/// Un paramètre de type chaîne, avec sa description.
pub fn str_prop(desc: &str) -> Value {
    json!({ "type": "string", "description": desc })
}

/// Le jeton d'avancement de l'appel en cours (`_meta.progressToken`), quand
/// Locaryn suit l'appel : la sortie d'une commande lui est alors envoyée au
/// fil de l'eau. Les appels sont traités un par un : un seul jeton à la fois.
static JETON: std::sync::Mutex<Option<Value>> = std::sync::Mutex::new(None);
static RANG: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Envoyer un morceau de sortie à Locaryn pendant l'appel en cours.
pub fn progres(message: &str) {
    if message.is_empty() {
        return;
    }
    let Some(jeton) = JETON.lock().ok().and_then(|j| j.clone()) else {
        return;
    };
    let rang = RANG.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    let notification = json!({
        "jsonrpc": "2.0",
        "method": "notifications/progress",
        "params": {
            "progressToken": jeton,
            "progress": rang,
            "message": message,
            // La sortie brute d'un programme, pas une phrase d'état.
            "_meta": { "output": true }
        }
    });
    if let Ok(ligne) = serde_json::to_string(&notification) {
        let mut sortie = std::io::stdout().lock();
        let _ = writeln!(sortie, "{ligne}");
        let _ = sortie.flush();
    }
}

fn success(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error_response(id: Value, code: i64, message: String) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Répond aux requêtes de `stdin` jusqu'à sa fermeture.
///
/// `tools` est la réponse complète de `tools/list` ; `call` exécute un outil.
pub async fn serve<F, Fut>(server_name: &str, version: &str, tools: Value, call: F)
where
    F: Fn(String, Value) -> Fut,
    Fut: Future<Output = Result<Value, String>>,
{
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut recues = VecDeque::new();
    loop {
        let line = match recues.pop_front() {
            Some(ligne) => ligne,
            None => match lines.next_line().await {
                Ok(Some(ligne)) => ligne,
                _ => return,
            },
        };
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(request) => {
                let reponse = handle(&request, server_name, version, &tools, &call);
                match sauf_annulation(&request["id"], reponse, &mut lines, &mut recues).await {
                    Some(reponse) => reponse,
                    None => {
                        poser_le_jeton(None);
                        continue;
                    }
                }
            }
            Err(error) => error_response(Value::Null, -32700, format!("JSON invalide : {error}")),
        };
        if response.is_null() {
            continue;
        }
        if let Ok(serialized) = serde_json::to_string(&response) {
            println!("{serialized}");
            if let Err(e) = std::io::stdout().flush() {
                eprintln!("sortie standard fermée : {e}");
                return;
            }
        }
    }
}

/// Mener un appel à sa réponse, sauf si Locaryn l'annule en route
/// (`notifications/cancelled`) : `None`, et ce qu'il faisait s'arrête. Les
/// autres lignes reçues entre-temps attendent leur tour.
async fn sauf_annulation<R: AsyncBufRead + Unpin>(
    id: &Value,
    appel: impl Future<Output = Value>,
    lignes: &mut Lines<R>,
    recues: &mut VecDeque<String>,
) -> Option<Value> {
    tokio::pin!(appel);
    let mut ouverte = true;
    loop {
        tokio::select! {
            reponse = &mut appel => return Some(reponse),
            ligne = lignes.next_line(), if ouverte => match ligne {
                Ok(Some(ligne)) if annule(&ligne, id) => return None,
                Ok(Some(ligne)) => recues.push_back(ligne),
                _ => ouverte = false,
            }
        }
    }
}

fn annule(ligne: &str, id: &Value) -> bool {
    serde_json::from_str::<Value>(ligne).is_ok_and(|m| {
        m["method"] == "notifications/cancelled" && !id.is_null() && m["params"]["requestId"] == *id
    })
}

fn poser_le_jeton(jeton: Option<Value>) {
    if let Ok(mut j) = JETON.lock() {
        *j = jeton;
    }
}

async fn handle<F, Fut>(
    request: &Value,
    server_name: &str,
    version: &str,
    tools: &Value,
    call: &F,
) -> Value
where
    F: Fn(String, Value) -> Fut,
    Fut: Future<Output = Result<Value, String>>,
{
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let method = request
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match method {
        "initialize" => success(
            id,
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": server_name, "version": version }
            }),
        ),
        "tools/list" => success(id, tools.clone()),
        "tools/call" => {
            let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            poser_le_jeton(params.pointer("/_meta/progressToken").cloned());
            let resultat = call(name, args).await;
            poser_le_jeton(None);
            match resultat {
                Ok(value) => success(id, text_content(&value)),
                Err(error) => error_response(id, -32000, error),
            }
        }
        m if m.starts_with("notifications/") => Value::Null,
        _ => error_response(id, -32601, format!("méthode MCP inconnue : {method}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn un_outil_inconnu_remonte_son_erreur() {
        let requete = json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"x"}});
        let rep = handle(&requete, "t", "0", &json!({}), &|n: String, _| async move {
            Err(format!("inconnu : {n}"))
        })
        .await;
        assert_eq!(rep["error"]["message"], "inconnu : x");
        assert_eq!(rep["id"], 7);
    }

    #[tokio::test]
    async fn un_appel_annule_s_arrete_et_les_autres_attendent_leur_tour() {
        let entree = concat!(
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":6}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":8,"method":"tools/list"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}}"#,
            "\n",
        );
        let mut lignes = BufReader::new(entree.as_bytes()).lines();
        let mut recues = VecDeque::new();
        let sans_fin = std::future::pending::<Value>();
        let rep = sauf_annulation(&json!(7), sans_fin, &mut lignes, &mut recues).await;
        assert!(rep.is_none());
        assert_eq!(recues.len(), 2);
    }

    #[tokio::test]
    async fn une_notification_ne_recoit_pas_de_reponse() {
        let requete = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        let rep = handle(&requete, "t", "0", &json!({}), &|_: String, _| async {
            Ok(json!({}))
        })
        .await;
        assert!(rep.is_null());
    }
}
