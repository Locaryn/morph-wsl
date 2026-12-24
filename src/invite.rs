//! Le programme attend-il une réponse ?
//!
//! Un programme n'annonce pas qu'il lit le clavier. On le reconnaît comme le
//! ferait quelqu'un devant l'écran : il s'est tu, et ce qu'il a laissé au
//! curseur est une question, une invite ou un menu. Un simple silence n'en est
//! pas une — une compilation se tait des dizaines de secondes.

use regex::Regex;
use std::sync::LazyLock;
use std::time::Duration;

/// Silence après une question reconnaissable à ses mots (`[Y/n]`).
const SILENCE_NET: Duration = Duration::from_millis(500);
/// Silence après une ligne qui finit comme une invite (`Nom : `).
const SILENCE_INVITE: Duration = Duration::from_millis(1_000);
/// Silence après un menu, ou une question suivie d'un retour à la ligne.
const SILENCE_MENU: Duration = Duration::from_millis(1_500);
/// Lignes examinées autour du curseur.
const LIGNES_VUES: usize = 14;

/// Ce que l'écran montre au moment de juger.
pub(crate) struct Vue<'a> {
    pub ligne_du_curseur: &'a str,
    pub lignes: &'a [String],
    pub plein_ecran: bool,
    pub silence: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Attente {
    Question {
        texte: String,
        /// Un mot de passe : la réponse ne doit passer par personne d'autre.
        secrete: bool,
    },
    Menu {
        texte: String,
    },
}

impl Attente {
    pub fn texte(&self) -> &str {
        match self {
            Self::Question { texte, .. } | Self::Menu { texte } => texte,
        }
    }

    pub fn secrete(&self) -> bool {
        matches!(self, Self::Question { secrete: true, .. })
    }
}

fn motif(source: &str) -> Regex {
    Regex::new(source).expect("motif d'invite valide")
}

/// Une question reconnaissable à ses mots, en fin de ligne.
static NETTE: LazyLock<Regex> = LazyLock::new(|| {
    motif(
        r"(?i)([\[(]\s*(y(es)?|o(ui)?)\s*/\s*n(on?)?\b.*[\])]|\b(y/n|yes/no|oui/non|o/n)\b|press (any key|enter|return|\S+ to)|appuyez sur|any key to continue|hit (enter|return))[^\n]{0,40}$",
    )
});

/// Une question suivie de sa réponse par défaut, et de l'espace où l'on
/// tape : `package name: (demo) `, `Version (1.0.0) `.
static DEFAUT: LazyLock<Regex> = LazyLock::new(|| motif(r"\w[:?]?\s*\([^()]{0,60}\) +$"));

static MOT_DE_PASSE: LazyLock<Regex> = LazyLock::new(|| {
    motif(
        r"(?i)(password|passphrase|passwort|contraseña|mot de passe|phrase de passe|phrase secrète|\bpin\b)[^\n]{0,80}[:>?]\s*$",
    )
});

/// Une barre ou un pourcentage : la ligne d'un travail en cours.
static BARRE: LazyLock<Regex> =
    LazyLock::new(|| motif(r"\d\s?%|[#=█▉▊▋▌▍▎▏░▒▓━-]{2}[>\])| ]*$|\.\.\.\s*$|…\s*$"));

static MENU: LazyLock<Regex> = LazyLock::new(|| {
    motif(
        r"(?i)(arrow keys|use arrows|flèches|↑|space to select|<space>|enter to (select|confirm))",
    )
});

/// La ligne choisie d'un menu : `> Option`, `❯ Option`, `(•) Option`.
static CHOISIE: LazyLock<Regex> = LazyLock::new(|| motif(r"^\s*([>❯›→▸▶➤*»]|\([•*xX]\)|◉)\s+\S"));

/// Ce que le programme attend, ou `None` s'il travaille (ou dort).
pub(crate) fn reconnaitre(vue: &Vue<'_>) -> Option<Attente> {
    if vue.silence < SILENCE_NET {
        return None;
    }
    let ligne = vue.ligne_du_curseur.trim_end();
    if NETTE.is_match(ligne) || MOT_DE_PASSE.is_match(ligne) {
        return Some(question(vue, MOT_DE_PASSE.is_match(ligne)));
    }
    let fin = &vue.lignes[vue.lignes.len().saturating_sub(LIGNES_VUES)..];
    if fin.iter().any(|l| MENU.is_match(l)) && vue.silence >= SILENCE_INVITE {
        return Some(menu(fin));
    }
    if vue.silence >= SILENCE_INVITE && ressemble_a_une_invite(vue.ligne_du_curseur) {
        return Some(question(vue, false));
    }
    if vue.silence < SILENCE_MENU {
        return None;
    }
    if vue.plein_ecran || a_une_ligne_choisie(fin) {
        return Some(menu(fin));
    }
    let derniere = fin.iter().rev().find(|l| !l.trim().is_empty())?;
    let posee =
        ligne.is_empty() && (derniere.trim_end().ends_with('?') || NETTE.is_match(derniere));
    posee.then(|| question(vue, false))
}

/// Le curseur est resté derrière `Nom :`, `>>>`, `Choix ?`, `$`.
fn ressemble_a_une_invite(ligne: &str) -> bool {
    let Some(dernier) = ligne.trim_end().chars().last() else {
        return false;
    };
    let ouverte = matches!(dernier, ':' | '?' | '>' | '$' | '#' | '»' | '❯' | ']');
    (ouverte || DEFAUT.is_match(ligne)) && !BARRE.is_match(ligne)
}

/// Une seule ligne marquée parmi d'autres : le choix courant d'un menu. Deux
/// lignes `> commande`, comme celles de npm, n'en sont pas un.
fn a_une_ligne_choisie(lignes: &[String]) -> bool {
    let choisies: Vec<usize> = lignes
        .iter()
        .enumerate()
        .filter(|(_, l)| CHOISIE.is_match(l))
        .map(|(i, _)| i)
        .collect();
    let [seule] = choisies[..] else {
        return false;
    };
    let voisine = |i: Option<usize>| {
        i.and_then(|i| lignes.get(i))
            .is_some_and(|l| l.starts_with("  ") && !l.trim().is_empty())
    };
    voisine(seule.checked_sub(1)) || voisine(Some(seule + 1))
}

/// La question, avec les lignes qui la précèdent d'un même tenant.
fn question(vue: &Vue<'_>, secrete: bool) -> Attente {
    Attente::Question {
        texte: bloc(vue.lignes, 4),
        secrete,
    }
}

fn menu(lignes: &[String]) -> Attente {
    Attente::Menu {
        texte: bloc(lignes, LIGNES_VUES),
    }
}

/// Les dernières lignes d'un même tenant, `max` au plus.
fn bloc(lignes: &[String], max: usize) -> String {
    let fin = lignes
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .map_or(0, |i| i + 1);
    let lignes = &lignes[..fin];
    let debut = lignes
        .iter()
        .rposition(|l| l.trim().is_empty())
        .map_or(0, |i| i + 1)
        .max(lignes.len().saturating_sub(max));
    lignes[debut..].join("\n").trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn juger(ecran: &str, silence_ms: u64) -> Option<Attente> {
        let lignes: Vec<String> = ecran.split('\n').map(str::to_string).collect();
        reconnaitre(&Vue {
            ligne_du_curseur: lignes.last().map_or("", String::as_str),
            lignes: &lignes,
            plein_ecran: false,
            silence: Duration::from_millis(silence_ms),
        })
    }

    #[test]
    fn les_questions_courantes_sont_reconnues() {
        for q in [
            "Do you want to continue? [Y/n] ",
            "Voulez-vous continuer ? [O/n] ",
            "Is this OK? (yes) ",
            "Proceed (y/N)?",
            "Ok to proceed? (y) ",
            "package name: (demo) ",
            "Version (1.0.0) ",
            "Nom : ",
            "Choisir une option (1-3) > ",
            ">>> ",
            "Press any key to continue . . . ",
            "Répertoire [C:\\outils]",
        ] {
            assert!(juger(q, 1_200).is_some(), "« {q} »");
        }
        assert!(juger("Combien ?\n", 2_000).is_some());
    }

    #[test]
    fn un_travail_silencieux_n_est_pas_une_question() {
        for t in [
            "Compiling serde v1.0.2\n",
            "Telechargement 45%",
            "[=====>     ]",
            "[##########]",
            "Resolving dependencies...",
            "Installation des paquets (12 sur 30)",
            "> demo@1.0.0 build\n> tsc -p .\n\n",
            "total 12\n-rw-r--r-- notes.txt\n",
            "",
        ] {
            assert_eq!(juger(t, 60_000), None, "« {t} »");
        }
        // Une question encore en train de s'écrire.
        assert_eq!(juger("Nom : ", 300), None);
    }

    #[test]
    fn un_mot_de_passe_est_secret() {
        for q in [
            "[sudo] password for tealo: ",
            "Enter passphrase for key '/home/a/.ssh/id': ",
            "Mot de passe : ",
        ] {
            assert!(juger(q, 600).is_some_and(|a| a.secrete()), "« {q} »");
        }
        assert!(juger("Nom : ", 1_200).is_some_and(|a| !a.secrete()));
    }

    #[test]
    fn un_menu_aux_fleches_est_reconnu() {
        let menu = juger("journal\n\nChoisissez :\n  Vue\n> React\n  Svelte\n", 1_600);
        assert_eq!(
            menu.map(|m| m.texte().to_string()).as_deref(),
            Some("Choisissez :\n  Vue\n> React\n  Svelte")
        );
        assert!(juger("? Framework (Use arrow keys)\n❯ Vue\n  React", 1_100).is_some());
    }

    #[test]
    fn la_question_vient_avec_ce_qui_l_introduit() {
        let a = juger("1) petit\n2) grand\nTaille : ", 1_200).expect("question");
        assert_eq!(a.texte(), "1) petit\n2) grand\nTaille :");
    }
}
