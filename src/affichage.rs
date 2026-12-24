//! Ce qu'un programme affiche : pour Locaryn au fil de l'eau, pour le modèle
//! tel qu'il reste à l'écran, et la question qu'il pose quand il en pose une.

use crate::ecran::{Ecran, Repere};
use crate::invite::{reconnaitre, Attente, Vue};
use std::time::{Duration, Instant};

/// Taille du terminal donné aux programmes.
pub const COLONNES: usize = 120;
pub const RANGS: usize = 30;
/// Sortie brute gardée entre deux envois à Locaryn ; au-delà, seule la fin.
const DIRECT_MAX: usize = 64 * 1024;
/// Lignes déjà lues, reprises avec un écran redessiné : un menu sans son
/// titre ne se comprend pas.
const CONTEXTE: usize = 12;

pub struct Affichage {
    ecran: Ecran,
    /// Ce que le modèle a déjà lu.
    lu: Repere,
    /// Ce que Locaryn n'a pas encore reçu, tel que le programme l'a écrit.
    direct: String,
    /// Les avis de WSL lui-même, à part de la sortie du programme.
    avis: Vec<String>,
    vu: Instant,
    a_ecrit: bool,
    /// La question déjà rendue au modèle : la relire n'en est pas une nouvelle.
    rendue: Option<Attente>,
}

impl Affichage {
    pub fn nouveau() -> Self {
        Self {
            ecran: Ecran::nouveau(COLONNES, RANGS, false),
            lu: Repere::default(),
            direct: String::new(),
            avis: Vec::new(),
            vu: Instant::now(),
            a_ecrit: false,
            rendue: None,
        }
    }

    pub fn ecrire(&mut self, texte: &str) {
        if texte.is_empty() {
            return;
        }
        self.ecran.ecrire(texte);
        self.direct.push_str(texte);
        if self.direct.len() > DIRECT_MAX {
            let voulu = self.direct.len() - DIRECT_MAX / 2;
            let coupe = self.direct[..]
                .char_indices()
                .find(|(i, c)| *i >= voulu && *c == '\n')
                .map_or(self.direct.len(), |(i, _)| i);
            self.direct.replace_range(..coupe, "\r\n…");
        }
        self.vu = Instant::now();
        self.a_ecrit = true;
    }

    /// L'erreur standard de `wsl.exe` : ses avis, ou une erreur à montrer.
    pub fn ecrire_erreur(&mut self, ligne: &str) {
        match ligne.strip_prefix("wsl: ") {
            Some(avis) => self.avis.push(avis.trim_end().to_string()),
            None => self.ecrire(&ligne.replace('\n', "\r\n")),
        }
    }

    pub fn prendre_le_direct(&mut self) -> String {
        std::mem::take(&mut self.direct)
    }

    pub fn prendre_les_avis(&mut self) -> Vec<String> {
        std::mem::take(&mut self.avis)
    }

    /// Ce que le programme demande au terminal (la place du curseur).
    pub fn prendre_reponses(&mut self) -> Vec<u8> {
        self.ecran.prendre_reponses()
    }

    pub fn fleches_application(&self) -> bool {
        self.ecran.fleches_application()
    }

    /// Les lignes en vidéo inverse : le choix courant d'un menu plein écran.
    pub fn surlignes(&self) -> Vec<String> {
        self.ecran.surlignes()
    }

    /// Le programme a écrit, puis s'est tu depuis `duree`.
    pub fn muet_depuis(&self, duree: Duration) -> bool {
        self.a_ecrit && self.vu.elapsed() >= duree
    }

    /// La question posée en ce moment, s'il y en a une.
    pub fn attente(&self) -> Option<Attente> {
        let lignes = self.ecran.contenu();
        reconnaitre(&Vue {
            ligne_du_curseur: &self.ecran.ligne_du_curseur(),
            lignes: &lignes,
            plein_ecran: self.ecran.plein_ecran(),
            silence: self.vu.elapsed(),
        })
    }

    /// Une question que le modèle n'a pas encore reçue.
    pub fn question_neuve(&self) -> bool {
        self.attente()
            .is_some_and(|a| self.rendue.as_ref() != Some(&a))
    }

    pub fn rendre(&mut self, attente: Option<Attente>) {
        self.rendue = attente;
    }

    /// Une réponse vient d'être tapée : le silence se compte à partir d'ici.
    pub fn repondu(&mut self) {
        self.rendue = None;
        self.vu = Instant::now();
    }

    /// Ce qui est nouveau pour le modèle, tel qu'affiché.
    pub fn lire(&mut self) -> String {
        let avant = self.lu.clone();
        let debut = avant.cadre().is_empty();
        let suite = self.ecran.suite(&mut self.lu, &str::to_string);
        let mut lignes: Vec<String> = Vec::new();
        match self.ecran.debut_perdu().filter(|_| debut) {
            Some((tete, perdues)) => {
                lignes.extend(tete.iter().map(|l| l.trim_end().to_string()));
                if perdues > 0 {
                    lignes.push(format!("… {perdues} lignes omises …"));
                }
            }
            None if suite.sautees > 0 => {
                lignes.push(format!("… {} lignes omises …", suite.sautees));
            }
            None if suite.communes + 1 < avant.cadre().len() => {
                lignes.extend_from_slice(contexte(&avant.cadre()[..suite.communes]));
            }
            None => {}
        }
        lignes.extend(suite.lignes);
        lignes.join("\n").trim_matches('\n').to_string()
    }
}

/// Les dernières lignes d'un même tenant.
fn contexte(lignes: &[String]) -> &[String] {
    let debut = lignes
        .iter()
        .rposition(String::is_empty)
        .map_or(0, |i| i + 1)
        .max(lignes.len().saturating_sub(CONTEXTE));
    &lignes[debut..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn une_barre_est_lue_dans_son_dernier_etat_et_envoyee_brute() {
        let mut a = Affichage::nouveau();
        a.ecrire("\r10%\r50%\r100%\r\nfini\r\n");
        assert_eq!(a.prendre_le_direct(), "\r10%\r50%\r100%\r\nfini\r\n");
        assert_eq!(a.prendre_le_direct(), "");
        assert_eq!(a.lire(), "100%\nfini");
        a.ecrire("suite\r\n");
        assert_eq!(a.lire(), "suite");
    }

    #[test]
    fn un_flot_garde_son_debut_et_sa_fin() {
        let mut a = Affichage::nouveau();
        for i in 0..20_000 {
            a.ecrire(&format!("ligne {i}\r\n"));
        }
        assert!(a.prendre_le_direct().len() <= DIRECT_MAX);
        let lu = a.lire();
        assert!(lu.starts_with("ligne 0\nligne 1\n") && lu.ends_with("ligne 19999"));
        assert!(lu.contains("lignes omises"));
    }

    #[test]
    fn les_avis_de_wsl_ne_sont_pas_la_sortie() {
        let mut a = Affichage::nouveau();
        a.ecrire_erreur("wsl: Failed to start the systemd user session for 'a'.\n");
        a.ecrire_erreur("introuvable\n");
        assert_eq!(a.lire(), "introuvable");
        assert_eq!(a.prendre_les_avis().len(), 1);
    }
}
