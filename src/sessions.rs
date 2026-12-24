//! Les programmes interactifs : un script qui pose des questions, un
//! installateur qui attend « [Y/n] », un REPL.
//!
//! `wsl_run` attend la fin de la commande : un programme qui attend une
//! réponse le bloquait jusqu'au délai. Ici, `wsl_start` lance le programme et
//! rend la main dès qu'il se tait (il attend sans doute une entrée) ;
//! `wsl_send` lui écrit, `wsl_read` relit ce qu'il a écrit depuis, `wsl_stop`
//! l'arrête. Le programme tourne dans un pseudo-terminal (`script`), comme
//! dans une vraie console : les invites qui ne s'affichent qu'à un humain
//! (sudo, apt, read -p) apparaissent.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use crate::affichage::{Affichage, COLONNES, RANGS};
use crate::invite::Attente;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

/// Sessions ouvertes au plus : chacune garde un processus WSL vivant.
const SESSIONS_MAX: usize = 8;
/// Durée de vie d'une session, sans exception.
const VIE_MAX_S: u64 = 3600;
/// Silence après lequel `wsl_start` rend la main sans avoir vu de question.
const SILENCE: Duration = Duration::from_millis(1500);
/// Entre deux regards sur le programme, donc entre deux envois à Locaryn.
const CADENCE: Duration = Duration::from_millis(200);

struct Session {
    _enfant: tokio::process::Child,
    entree: Option<tokio::process::ChildStdin>,
    affichage: Arc<Mutex<Affichage>>,
    /// Code de sortie, une fois le programme terminé.
    fin: Arc<Mutex<Option<Option<i32>>>>,
    distro: String,
    commande: String,
}

fn verrou(a: &Mutex<Affichage>) -> MutexGuard<'_, Affichage> {
    // Un verrou empoisonné ne garde qu'un affichage : on le reprend.
    a.lock().unwrap_or_else(|e| e.into_inner())
}

fn sessions() -> &'static tokio::sync::Mutex<HashMap<String, Session>> {
    static S: OnceLock<tokio::sync::Mutex<HashMap<String, Session>>> = OnceLock::new();
    S.get_or_init(|| tokio::sync::Mutex::new(HashMap::new()))
}

fn texte<'a>(args: &'a Value, cle: &str) -> Option<&'a str> {
    args.get(cle).and_then(Value::as_str)
}

fn attente(args: &Value, defaut: u64) -> Duration {
    Duration::from_secs(args["wait_s"].as_u64().unwrap_or(defaut).clamp(1, 120))
}

/// Ce qui met fin à l'attente sur une session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FinAtteinte {
    /// Le programme s'est terminé (son code de sortie est rendu).
    Terminee,
    /// Il pose une question, ou s'est tu (pour `wsl_start`).
    Invite,
    /// Le délai de l'appelant est écoulé (le programme peut encore tourner).
    Delai,
}

/// L'appel est abandonné en route (la personne arrête la réponse) : le
/// programme qu'il attendait s'arrête avec lui.
struct Abandon<'a> {
    session: &'a str,
    mene_au_bout: bool,
}

impl Drop for Abandon<'_> {
    fn drop(&mut self) {
        if self.mene_au_bout {
            return;
        }
        let session = self.session.to_string();
        tokio::spawn(async move { sessions().lock().await.remove(&session) });
    }
}

/// Attendre que le programme pose une question, se termine, ou que le délai
/// passe ; pendant ce temps, sa sortie part en direct à Locaryn. `silence` :
/// un simple silence rend aussi la main (`wsl_start`, dont le programme est
/// interactif par nature). Une compilation peut se taire un moment.
pub(crate) async fn attendre(
    id: &str,
    delai: Duration,
    silence: bool,
) -> Result<(Value, FinAtteinte), String> {
    let debut = Instant::now();
    let mut garde = Abandon {
        session: id,
        mene_au_bout: false,
    };
    let fin = loop {
        tokio::time::sleep(CADENCE).await;
        let mut s = sessions().lock().await;
        let x = s.get_mut(id).ok_or_else(|| inconnue(id))?;
        let fini = x.fin.lock().ok().and_then(|f| *f).is_some();
        let (direct, reponses, question) = {
            let mut a = verrou(&x.affichage);
            let muet = silence && a.muet_depuis(SILENCE) && debut.elapsed() >= SILENCE;
            (
                a.prendre_le_direct(),
                a.prendre_reponses(),
                muet || a.question_neuve(),
            )
        };
        crate::mcp::progres(&direct);
        if let Some(e) = x.entree.as_mut().filter(|_| !reponses.is_empty() && !fini) {
            if let Err(e) = e.write_all(&reponses).await {
                eprintln!("réponse du terminal non remise : {e}");
            }
        }
        if fini {
            break FinAtteinte::Terminee;
        }
        if question {
            break FinAtteinte::Invite;
        }
        if debut.elapsed() >= delai {
            break FinAtteinte::Delai;
        }
    };
    garde.mene_au_bout = true;
    Ok((rendre(id).await?, fin))
}

/// `waiting`, et la question posée : ce que Locaryn montre à la personne.
fn decrire_attente(r: &mut Value, attente: &Attente) {
    r["waiting"] = json!(true);
    r["question"] = json!(attente.texte());
    r["secret"] = json!(attente.secrete());
    r["note"] = json!(match attente {
        Attente::Menu { .. } => "Le programme montre un menu : wsl_send avec keys (up, down, space, tab, enter), relisez avec wsl_read, ou arrêtez-le avec wsl_stop.",
        a if a.secrete() => "Le programme demande un mot de passe : wsl_send avec input = {{secret:nom}} (ask_secret le fait saisir à l'utilisateur s'il manque au coffre), ou wsl_stop.",
        _ => "Le programme attend une réponse : répondez avec wsl_send (input), relisez avec wsl_read, ou arrêtez-le avec wsl_stop.",
    });
}

fn inconnue(id: &str) -> String {
    format!("session « {id} » inconnue ou terminée : relancez le programme avec wsl_start")
}

/// Ce qui est nouveau depuis la dernière lecture, et l'état du programme.
async fn rendre(id: &str) -> Result<Value, String> {
    let mut s = sessions().lock().await;
    let x = s.get_mut(id).ok_or_else(|| inconnue(id))?;
    // Les flux sont fermés mais le code n'est pas encore lu : le processus
    // finit de sortir, on l'attend un instant plutôt que de rendre « null ».
    if x.fin.lock().ok().and_then(|f| *f) == Some(None) {
        if let Ok(Ok(statut)) =
            tokio::time::timeout(Duration::from_millis(1500), x._enfant.wait()).await
        {
            if let Ok(mut f) = x.fin.lock() {
                *f = Some(statut.code());
            }
        }
    }
    let fin = x.fin.lock().ok().and_then(|f| *f);
    let (sortie, avis, attente, choisies) = {
        let mut a = verrou(&x.affichage);
        let attente = fin.is_none().then(|| a.attente()).flatten();
        a.rendre(attente.clone());
        let choisies = matches!(attente, Some(Attente::Menu { .. }))
            .then(|| a.surlignes())
            .unwrap_or_default();
        (a.lire(), a.prendre_les_avis(), attente, choisies)
    };
    let mut r = json!({
        "session": id,
        "distro": x.distro,
        "command": x.commande,
        "output": crate::tools::tronque(&sortie),
        "running": fin.is_none(),
    });
    // Les avis de WSL (« wsl: Failed to start the systemd user session… »)
    // ne viennent pas de la commande : à part, comme dans wsl_run.
    if !choisies.is_empty() {
        r["highlighted"] = json!(choisies);
    }
    if !avis.is_empty() {
        r["wsl_notice"] = json!(avis.join("\n"));
    }
    match fin {
        Some(code) => {
            r["exit_code"] = json!(code);
            s.remove(id);
        }
        // Une question à l'écran : on le dit. Un simple silence (compilation,
        // téléchargement) n'en est pas une : relire suffit.
        None => match &attente {
            Some(a) => decrire_attente(&mut r, a),
            None => {
                r["note"] =
                    json!("Le programme travaille encore : relisez la suite avec wsl_read.");
            }
        },
    }
    Ok(r)
}

pub async fn start(args: &Value) -> Result<Value, String> {
    let commande = texte(args, "command")
        .filter(|c| !c.trim().is_empty())
        .ok_or("command est obligatoire")?;
    if args["confirmed"] != json!(true) {
        if let Some(motif) = crate::tools::catastrophique(commande) {
            return Ok(json!({
                "refused": true,
                "reason": format!("commande qui détruirait le système ou un disque (« {} »)", motif.trim()),
                "next": "Non lancée. Si l'utilisateur la veut vraiment, rappelez avec confirmed=true."
            }));
        }
    }
    let root = args["as_root"] == json!(true);
    let distro = crate::wsl::choisir(texte(args, "distro")).await?;
    let dossier = texte(args, "cwd").filter(|c| !c.trim().is_empty());
    let id = lancer(
        commande,
        distro,
        dossier,
        root,
        texte(args, "sudo_password")
            .filter(|p| !p.is_empty())
            .map(str::to_string),
        VIE_MAX_S,
    )
    .await?;
    attendre(&id, attente(args, 5), true).await.map(|(v, _)| v)
}

/// Lancer une commande dans un pseudo-terminal et rendre l'identifiant de sa
/// session : le corps commun de `wsl_start` et de `wsl_run`. `delai_s` borne
/// la commande elle-même (par `timeout -k 5`), pas l'attente de l'appelant :
/// c'est ce qui laisse une session vivante après un retour de main.
pub(crate) async fn lancer(
    commande: &str,
    distro: String,
    dossier: Option<&str>,
    root: bool,
    mot_de_passe: Option<String>,
    delai_s: u64,
) -> Result<String, String> {
    {
        let mut s = sessions().lock().await;
        // Les sessions terminées et déjà relues n'occupent plus de place.
        s.retain(|_, x| x.fin.lock().ok().and_then(|f| *f).is_none());
        if s.len() >= SESSIONS_MAX {
            return Err(format!(
                "{SESSIONS_MAX} programmes interactifs tournent déjà : arrêtez-en un avec wsl_stop"
            ));
        }
    }
    let vie = delai_s.to_string();
    // Un pseudo-terminal quand `script` est là (util-linux, présent sur
    // Ubuntu/Debian/Kali…), sinon un shell simple.
    let lanceur = r#"if command -v script >/dev/null 2>&1; then exec script -qfec "$1" /dev/null; elif command -v bash >/dev/null 2>&1; then exec bash -lc "$1"; else exec sh -lc "$1"; fi"#;
    if mot_de_passe
        .as_deref()
        .is_some_and(|p| p.contains("{{secret:"))
    {
        return Err(
            "sudo_password n'a pas été rempli par le coffre : mettez Locaryn à jour.".into(),
        );
    }
    let avec_sudo = mot_de_passe.is_some() && crate::tools::utilise_sudo(commande);
    // `stty -echo` d'abord : le pseudo-terminal réaffiche tout ce qu'on lui
    // écrit, et un mot de passe sudo ne doit jamais revenir dans la sortie.
    // Une taille d'écran connue : sans elle, les barres et les menus se
    // dessinent pour un terminal de zéro colonne.
    let taille = format!("stty cols {COLONNES} rows {RANGS} 2>/dev/null; ");
    let lancee = if avec_sudo {
        format!(
            "{taille}stty -echo 2>/dev/null; {}",
            crate::tools::prefixe_sudo(commande)
        )
    } else {
        format!("{taille}{commande}")
    };
    let a = crate::wsl::exec_args(
        &distro,
        dossier,
        root,
        &[
            "timeout", "-k", "5", &vie, "sh", "-c", lanceur, "locaryn", &lancee,
        ],
    );
    let mut cmd = tokio::process::Command::new("wsl.exe");
    cmd.args(&a)
        .env("WSL_UTF8", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let mut enfant = cmd
        .spawn()
        .map_err(|e| format!("wsl.exe introuvable ({e})"))?;
    let entree = enfant.stdin.take();
    let affichage = Arc::new(Mutex::new(Affichage::nouveau()));
    let fin = Arc::new(Mutex::new(None));
    let sortie = enfant.stdout.take().ok_or("stdout indisponible")?;
    let erreurs = enfant.stderr.take().ok_or("stderr indisponible")?;
    let lectures = [
        tokio::spawn(lire_la_sortie(sortie, affichage.clone())),
        tokio::spawn(lire_les_erreurs(erreurs, affichage.clone())),
    ];
    let close = fin.clone();
    tokio::spawn(async move {
        for lecture in lectures {
            if let Err(e) = lecture.await {
                eprintln!("lecture du programme interrompue : {e}");
            }
        }
        // Les deux flux fermés : le programme est terminé.
        if let Ok(mut f) = close.lock() {
            f.get_or_insert(None);
        }
    });
    let id = format!("s{}", rand_id());
    sessions().lock().await.insert(
        id.clone(),
        Session {
            _enfant: enfant,
            entree,
            affichage,
            fin,
            distro,
            commande: commande.to_string(),
        },
    );
    // Le code de sortie, une fois les flux fermés.
    {
        let id = id.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(300)).await;
                let mut s = sessions().lock().await;
                let Some(x) = s.get_mut(&id) else { return };
                if let Ok(Some(statut)) = x._enfant.try_wait() {
                    if let Ok(mut f) = x.fin.lock() {
                        *f = Some(statut.code());
                    }
                    return;
                }
            }
        });
    }
    // Le mot de passe sudo part une fois le terminal configuré
    // (`stty -echo` ci-dessus) : écrit plus tôt, le pseudo-terminal le
    // réafficherait dans la sortie de la commande.
    if avec_sudo {
        let p = mot_de_passe.unwrap_or_default();
        tokio::time::sleep(Duration::from_millis(400)).await;
        let mut s = sessions().lock().await;
        if let Some(x) = s.get_mut(&id) {
            if let Some(e) = x.entree.as_mut() {
                let _ = e.write_all(format!("{p}\n").as_bytes()).await;
                let _ = e.flush().await;
            }
        }
    }
    Ok(id)
}

async fn lire_la_sortie(mut flux: tokio::process::ChildStdout, affichage: Arc<Mutex<Affichage>>) {
    let mut bloc = vec![0u8; 64 * 1024];
    let mut attente = Vec::new();
    while let Ok(n) = flux.read(&mut bloc).await {
        if n == 0 {
            break;
        }
        attente.extend_from_slice(&bloc[..n]);
        verrou(&affichage).ecrire(&crate::wsl::prendre_utf8(&mut attente));
    }
}

/// `wsl.exe` y écrit ses avis, ligne par ligne ; la sortie du programme, elle,
/// passe tout entière par le pseudo-terminal.
async fn lire_les_erreurs(flux: tokio::process::ChildStderr, affichage: Arc<Mutex<Affichage>>) {
    let mut flux = BufReader::new(flux);
    let mut ligne = Vec::new();
    while let Ok(n) = flux.read_until(b'\n', &mut ligne).await {
        if n == 0 {
            break;
        }
        verrou(&affichage).ecrire_erreur(&String::from_utf8_lossy(&ligne));
        ligne.clear();
    }
}

fn rand_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("{:x}{}", t & 0xffff, N.fetch_add(1, Ordering::Relaxed) + 1)
}

/// Une touche nommée en sa séquence pour le terminal : flèches, espace,
/// tabulation… — de quoi cocher une case dans un menu `whiptail`/`dialog`
/// (flèches pour se déplacer, espace pour (dé)cocher, tab vers OK, entrée).
fn touche_vers_octets(nom: &str) -> Option<&'static [u8]> {
    Some(match nom.trim().to_ascii_lowercase().as_str() {
        "up" | "haut" => b"\x1b[A",
        "down" | "bas" => b"\x1b[B",
        "right" | "droite" => b"\x1b[C",
        "left" | "gauche" => b"\x1b[D",
        "space" | "espace" => b" ",
        "tab" => b"\t",
        // La touche Entrée, c'est le retour chariot : un menu whiptail/dialog
        // en mode brut n'attend que lui. En mode ligne (read -p), le terminal
        // le convertit en saut de ligne — il marche donc dans les deux cas.
        "enter" | "return" | "entree" | "entr\u{e9}e" => b"\r",
        "esc" | "escape" | "echap" => b"\x1b",
        "backspace" | "retour" => b"\x7f",
        "home" => b"\x1b[H",
        "end" | "fin" => b"\x1b[F",
        "pageup" => b"\x1b[5~",
        "pagedown" => b"\x1b[6~",
        "ctrl-c" | "ctrl_c" => b"\x03",
        _ => return None,
    })
}

/// Un programme en ncurses (`dialog`) demande les flèches sous leur autre
/// forme : `ESC O A` au lieu de `ESC [ A`.
fn selon_le_mode(sequence: &[u8], application: bool) -> Vec<u8> {
    match sequence {
        [0x1b, b'[', lettre] if application => vec![0x1b, b'O', *lettre],
        _ => sequence.to_vec(),
    }
}

pub async fn send(args: &Value) -> Result<Value, String> {
    let id = texte(args, "session").ok_or("session est obligatoire (rendue par wsl_start)")?;
    let mut octets: Vec<u8> = Vec::new();
    if args["ctrl_c"] == json!(true) {
        octets.push(0x03);
    } else if let Some(touches) = args.get("keys").and_then(Value::as_array) {
        let application = {
            let s = sessions().lock().await;
            let x = s.get(id).ok_or_else(|| inconnue(id))?;
            let mode = verrou(&x.affichage).fleches_application();
            mode
        };
        // Une suite de touches : naviguer dans un menu (flèches, espace, tab…).
        for t in touches {
            let Some(nom) = t.as_str() else { continue };
            match touche_vers_octets(nom) {
                Some(seq) => octets.extend(selon_le_mode(seq, application)),
                None => return Err(format!(
                    "touche inconnue « {nom} » : up, down, left, right, space, tab, enter, esc, backspace, home, end, pageup, pagedown"
                )),
            }
        }
    } else {
        let saisie = texte(args, "input").unwrap_or("");
        if saisie.contains("{{secret:") {
            return Err("input n'a pas été rempli par le coffre : mettez Locaryn à jour.".into());
        }
        octets.extend_from_slice(saisie.as_bytes());
        if args["enter"] != json!(false) {
            // Retour chariot : Entrée pour un programme en mode brut (TUI) comme
            // en mode ligne (read -p, que le terminal convertit en saut de ligne).
            octets.push(b'\r');
        }
    }
    {
        let mut s = sessions().lock().await;
        let x = s.get_mut(id).ok_or_else(|| inconnue(id))?;
        let e = x
            .entree
            .as_mut()
            .ok_or("l'entrée du programme est fermée")?;
        e.write_all(&octets)
            .await
            .map_err(|e| format!("écriture refusée : {e} (le programme s'est peut-être arrêté)"))?;
        let _ = e.flush().await;
        verrou(&x.affichage).repondu();
    }
    // Après une réponse, on attend la question suivante ou la fin, pas le
    // premier silence.
    attendre(id, attente(args, 15), false).await.map(|(v, _)| v)
}

pub async fn read(args: &Value) -> Result<Value, String> {
    let id = texte(args, "session").ok_or("session est obligatoire (rendue par wsl_start)")?;
    // Un silence seul ne rend pas la main : une compilation se tait des
    // dizaines de secondes, et chaque relecture coûtait une action au modèle.
    // On rend à la fin, à une question, ou au bout de `wait_s`.
    attendre(id, attente(args, 30), false).await.map(|(v, _)| v)
}

pub async fn stop(args: &Value) -> Result<Value, String> {
    let id = texte(args, "session").ok_or("session est obligatoire")?;
    let derniere = rendre(id).await.ok();
    sessions().lock().await.remove(id);
    Ok(
        json!({ "session": id, "stopped": true, "last_output": derniere.map(|d| d["output"].clone()) }),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn les_touches_de_navigation_deviennent_des_sequences() {
        assert_eq!(super::touche_vers_octets("down"), Some(&b"\x1b[B"[..]));
        assert_eq!(super::touche_vers_octets("space"), Some(&b" "[..]));
        assert_eq!(super::touche_vers_octets("Tab"), Some(&b"\t"[..]));
        assert!(super::touche_vers_octets("f13").is_none());
    }

    #[test]
    fn les_fleches_suivent_le_mode_du_programme() {
        assert_eq!(super::selon_le_mode(b"\x1b[B", false), b"\x1b[B");
        assert_eq!(super::selon_le_mode(b"\x1b[B", true), b"\x1bOB");
        assert_eq!(super::selon_le_mode(b"\x1b[5~", true), b"\x1b[5~");
    }
}
