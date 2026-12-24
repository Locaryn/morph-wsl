//! L'écran d'un terminal, tenu en mémoire.
//!
//! Une barre de progression n'écrit pas cent lignes : elle réécrit la même.
//! Lire la sortie brute d'un programme rend donc un texte qui n'a jamais été
//! affiché. Ici, la sortie est jouée comme le ferait un terminal (retours
//! chariot, déplacements du curseur, effacements, écran plein) et c'est ce
//! qui reste affiché que l'on lit, avec l'historique des lignes déjà passées.
//!
//! Ce fichier ne dépend que de la bibliothèque standard, pour qu'une extension
//! puisse en garder une copie dans son propre dépôt. Celle-ci suit
//! `packages/agent-runtime/src/commande/ecran.rs` de Locaryn.

use std::collections::VecDeque;

/// Lignes gardées du début d'une sortie.
const TETE_LIGNES: usize = 300;
/// Lignes et caractères gardés de la fin d'une sortie.
const QUEUE_LIGNES: usize = 4_000;
const QUEUE_OCTETS: usize = 400_000;
/// Une ligne plus longue (un fichier minifié) est coupée.
const LIGNE_MAX: usize = 8_000;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Case {
    lettre: char,
    inverse: bool,
}

const VIDE: Case = Case {
    lettre: ' ',
    inverse: false,
};
/// La seconde case d'un caractère large.
const SUITE_LARGE: char = '\0';

#[derive(Clone)]
struct Rang {
    cases: Vec<Case>,
    /// Ce rang prolonge le précédent, trop long pour la largeur.
    suite: bool,
    /// Du texte y a été remplacé par un autre : une barre, un menu.
    reecrit: bool,
}

impl Rang {
    fn neuf(cols: usize) -> Self {
        Self {
            cases: vec![VIDE; cols],
            suite: false,
            reecrit: false,
        }
    }

    fn texte(&self) -> String {
        self.cases
            .iter()
            .map(|c| c.lettre)
            .filter(|l| *l != SUITE_LARGE)
            .collect()
    }
}

/// Les lignes sorties par le haut de l'écran : le début et la fin.
#[derive(Default)]
struct Passe {
    tete: Vec<String>,
    queue: VecDeque<String>,
    octets: usize,
    total: usize,
}

impl Passe {
    fn ajouter(&mut self, rang: &Rang) {
        let texte = rang.texte();
        if rang.suite && self.total > 0 {
            self.prolonger(&texte);
            return;
        }
        if self.tete.len() < TETE_LIGNES {
            self.tete.push(texte.clone());
        }
        self.octets += texte.len();
        self.queue.push_back(texte);
        self.total += 1;
        while self.queue.len() > QUEUE_LIGNES || self.octets > QUEUE_OCTETS {
            let Some(perdue) = self.queue.pop_front() else {
                break;
            };
            self.octets -= perdue.len();
        }
    }

    fn prolonger(&mut self, texte: &str) {
        let dans_la_tete = self.total == self.tete.len();
        if let Some(derniere) = self.queue.back_mut() {
            if derniere.len() >= LIGNE_MAX {
                return;
            }
            derniere.push_str(texte);
            self.octets += texte.len();
        }
        if let Some(derniere) = self.tete.last_mut().filter(|_| dans_la_tete) {
            derniere.push_str(texte);
        }
    }

    /// Numéro de la première ligne encore dans la queue.
    fn premiere(&self) -> usize {
        self.total - self.queue.len()
    }
}

#[derive(Default)]
enum Lecture {
    #[default]
    Texte,
    Echap,
    Csi(String),
    /// Titre de fenêtre, lien : tout est ignoré jusqu'à la fin.
    Chaine {
        echap: bool,
    },
    Alphabet,
}

/// Où un lecteur en est : la première ligne qui pouvait encore changer, et ce
/// qu'il a vu à partir d'elle.
#[derive(Clone, Default)]
pub struct Repere {
    base: usize,
    cadre: Vec<String>,
}

impl Repere {
    /// Les dernières lignes vues, celles qui pouvaient encore changer.
    pub fn cadre(&self) -> &[String] {
        &self.cadre
    }
}

/// Ce qui a changé depuis un [`Repere`].
pub struct Suite {
    /// Lignes du repère encore identiques.
    pub communes: usize,
    /// Les lignes suivantes, nouvelles ou changées.
    pub lignes: Vec<String>,
    /// Lignes passées trop vite pour être gardées.
    pub sautees: usize,
}

pub struct Ecran {
    cols: usize,
    rangs: Vec<Rang>,
    x: usize,
    y: usize,
    /// Le dernier rang est plein : le prochain caractère passe à la ligne.
    plein: bool,
    inverse: bool,
    cadre_ligne: bool,
    sauve: (usize, usize),
    haut: usize,
    bas: usize,
    /// L'écran ordinaire, mis de côté pendant un programme en plein écran.
    principal: Option<(Vec<Rang>, usize, usize)>,
    fleches_application: bool,
    /// `\n` seul revient aussi en début de ligne (une sortie sans terminal).
    saut_complet: bool,
    passe: Passe,
    lecture: Lecture,
    dernier: char,
    reponses: Vec<u8>,
}

/// La largeur d'un caractère à l'écran.
fn largeur(c: char) -> usize {
    match c as u32 {
        0x300..=0x36F | 0x200B..=0x200F | 0xFE00..=0xFE0F => 0,
        0x1100..=0x115F
        | 0x2E80..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE6F
        | 0xFF00..=0xFF60
        | 0x1F300..=0x1F64F
        | 0x1F680..=0x1F6FF
        | 0x1F900..=0x1FAFF
        | 0x20000..=0x3FFFD => 2,
        _ => 1,
    }
}

/// L'alphabet de dessin des cadres (`ESC ( 0`), en caractères ordinaires.
fn trait_de_cadre(c: char) -> char {
    match c {
        'q' => '─',
        'x' => '│',
        'l' => '┌',
        'k' => '┐',
        'm' => '└',
        'j' => '┘',
        't' => '├',
        'u' => '┤',
        'v' => '┴',
        'w' => '┬',
        'n' => '┼',
        'a' => '▒',
        autre => autre,
    }
}

impl Ecran {
    pub fn nouveau(cols: usize, rangs: usize, saut_complet: bool) -> Self {
        let (cols, rangs) = (cols.max(10), rangs.max(2));
        Self {
            cols,
            rangs: vec![Rang::neuf(cols); rangs],
            x: 0,
            y: 0,
            plein: false,
            inverse: false,
            cadre_ligne: false,
            sauve: (0, 0),
            haut: 0,
            bas: rangs - 1,
            principal: None,
            fleches_application: false,
            saut_complet,
            passe: Passe::default(),
            lecture: Lecture::Texte,
            dernier: ' ',
            reponses: Vec::new(),
        }
    }

    /// Jouer un morceau de sortie.
    pub fn ecrire(&mut self, texte: &str) {
        for c in texte.chars() {
            match std::mem::take(&mut self.lecture) {
                Lecture::Texte => self.caractere(c),
                Lecture::Echap => self.apres_echap(c),
                Lecture::Csi(mut params) => {
                    if ('@'..='~').contains(&c) {
                        self.commande(&params, c);
                    } else {
                        if params.len() < 64 {
                            params.push(c);
                        }
                        self.lecture = Lecture::Csi(params);
                    }
                }
                Lecture::Chaine { echap } => {
                    if c != '\u{7}' && !(echap && c == '\\') {
                        self.lecture = Lecture::Chaine {
                            echap: c == '\u{1b}',
                        };
                    }
                }
                Lecture::Alphabet => self.cadre_ligne = c == '0',
            }
        }
    }

    /// Ce que le terminal doit répondre au programme (position du curseur…).
    pub fn prendre_reponses(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.reponses)
    }

    /// Un programme occupe tout l'écran (éditeur, menu `dialog`).
    pub fn plein_ecran(&self) -> bool {
        self.principal.is_some()
    }

    /// Le programme attend les flèches sous leur forme « application ».
    pub fn fleches_application(&self) -> bool {
        self.fleches_application
    }

    /// La ligne où se trouve le curseur, jusqu'à lui.
    pub fn ligne_du_curseur(&self) -> String {
        let mut debut = self.y;
        while debut > 0 && self.rangs[debut].suite {
            debut -= 1;
        }
        let mut texte: String = self.rangs[debut..self.y].iter().map(Rang::texte).collect();
        let fin = if self.plein { self.cols } else { self.x };
        texte.extend(
            self.rangs[self.y].cases[..fin]
                .iter()
                .map(|c| c.lettre)
                .filter(|l| *l != SUITE_LARGE),
        );
        texte
    }

    /// Les lignes de l'écran qui ont été réécrites sur place.
    pub fn lignes_reecrites(&self) -> Vec<String> {
        self.rangs
            .iter()
            .filter(|r| r.reecrit)
            .map(|r| r.texte().trim().to_string())
            .filter(|t| !t.is_empty())
            .collect()
    }

    /// Les passages en vidéo inverse : le choix courant de bien des menus.
    pub fn surlignes(&self) -> Vec<String> {
        let mut trouves = Vec::new();
        for rang in &self.rangs {
            let texte: String = rang
                .cases
                .iter()
                .filter(|c| c.inverse && c.lettre != SUITE_LARGE)
                .map(|c| c.lettre)
                .collect();
            if !texte.trim().is_empty() {
                trouves.push(texte.trim().to_string());
            }
        }
        trouves
    }

    /// Numéro de la première ligne qui peut encore changer.
    fn base(&self) -> usize {
        let entamee = self.rangs[0].suite && self.passe.total > 0;
        self.passe.total - usize::from(entamee)
    }

    /// Les lignes de l'écran, celles qui se prolongent recollées, sans les
    /// lignes vides sous le curseur.
    fn lignes_visibles(&self) -> Vec<String> {
        let dernier = self
            .rangs
            .iter()
            .rposition(|r| r.cases.iter().any(|c| c.lettre != ' '))
            .unwrap_or(0)
            .max(self.y);
        let mut lignes: Vec<String> = Vec::new();
        for rang in &self.rangs[..=dernier] {
            match lignes.last_mut().filter(|_| rang.suite) {
                Some(l) if l.len() < LIGNE_MAX => l.push_str(&rang.texte()),
                Some(_) => {}
                None => lignes.push(rang.texte()),
            }
        }
        lignes
    }

    /// Toutes les lignes gardées à partir du numéro `debut`, et combien il en
    /// manque juste après lui. Jamais vide.
    fn lignes_depuis(&self, debut: usize, voir: &dyn Fn(&str) -> String) -> (usize, Vec<String>) {
        let premiere = self.passe.premiere();
        let sautees = premiere.saturating_sub(debut);
        let mut lignes: Vec<String> = self
            .passe
            .queue
            .iter()
            .skip(debut.max(premiere) - premiere)
            .cloned()
            .collect();
        let mut visibles = self.lignes_visibles().into_iter();
        if let Some(l) = lignes.last_mut().filter(|_| self.rangs[0].suite) {
            l.extend(visibles.next());
        }
        lignes.extend(visibles);
        let propres = lignes.iter().map(|l| voir(l.trim_end())).collect();
        (sautees, propres)
    }

    /// Ce qui a changé depuis `repere`, qui avance jusqu'ici. `voir` s'applique
    /// à chaque ligne entière (masquer un secret).
    pub fn suite(&self, repere: &mut Repere, voir: &dyn Fn(&str) -> String) -> Suite {
        let (sautees, mut lignes) = self.lignes_depuis(repere.base, voir);
        let egales = lignes
            .iter()
            .zip(&repere.cadre)
            .take_while(|(a, b)| a == b)
            .count();
        // Toujours au moins une ligne à réécrire quand l'écran a raccourci.
        let communes = if sautees > 0 {
            0
        } else if lignes.len() < repere.cadre.len() {
            egales.min(lignes.len() - 1)
        } else {
            egales
        };
        let premiere = repere.base.max(self.passe.premiere());
        repere.base = self.base();
        repere.cadre = lignes[repere.base.saturating_sub(premiere)..].to_vec();
        lignes.drain(..communes);
        Suite {
            communes,
            lignes,
            sautees,
        }
    }

    /// Le contenu de l'écran, sans les lignes déjà sorties par le haut.
    pub fn contenu(&self) -> Vec<String> {
        let mut repere = Repere {
            base: self.base(),
            cadre: Vec::new(),
        };
        self.suite(&mut repere, &str::to_string).lignes
    }

    /// Le début d'une sortie dont la suite n'est plus gardée en entier, et
    /// combien de lignes manquent entre ce début et la suite.
    pub fn debut_perdu(&self) -> Option<(&[String], usize)> {
        let premiere = self.passe.premiere();
        let tete = &self.passe.tete[..premiere.min(self.passe.tete.len())];
        (premiere > 0).then_some((tete, premiere - tete.len()))
    }

    fn caractere(&mut self, c: char) {
        match c {
            '\u{1b}' => self.lecture = Lecture::Echap,
            '\r' => {
                self.x = 0;
                self.plein = false;
            }
            '\n' | '\u{b}' | '\u{c}' => {
                if self.saut_complet {
                    self.x = 0;
                }
                self.descendre(false);
            }
            '\u{8}' => {
                self.x = self.x.saturating_sub(1);
                self.plein = false;
            }
            '\t' => self.x = ((self.x / 8 + 1) * 8).min(self.cols - 1),
            c if (c as u32) < 0x20 || c == '\u{7f}' => {}
            c => self.poser(if self.cadre_ligne {
                trait_de_cadre(c)
            } else {
                c
            }),
        }
    }

    fn poser(&mut self, c: char) {
        let l = largeur(c);
        if l == 0 {
            return;
        }
        if self.plein || self.x + l > self.cols {
            self.x = 0;
            self.descendre(true);
        }
        let rang = &mut self.rangs[self.y];
        let avant = rang.cases[self.x].lettre;
        rang.reecrit |= avant != ' ' && avant != c;
        rang.cases[self.x] = Case {
            lettre: c,
            inverse: self.inverse,
        };
        if l == 2 {
            rang.cases[self.x + 1] = Case {
                lettre: SUITE_LARGE,
                inverse: self.inverse,
            };
        }
        self.dernier = c;
        self.x += l;
        self.plein = self.x >= self.cols;
        if self.plein {
            self.x = self.cols - 1;
        }
    }

    /// Passer au rang suivant ; `suite` quand c'est la même ligne qui continue.
    fn descendre(&mut self, suite: bool) {
        self.plein = false;
        if self.y == self.bas {
            self.defiler(self.haut, 1);
        } else if self.y + 1 < self.rangs.len() {
            self.y += 1;
        }
        self.rangs[self.y].suite |= suite;
    }

    /// Faire monter le contenu de la zone, `n` rangs disparaissant en `haut`.
    fn defiler(&mut self, haut: usize, n: usize) {
        let archive = haut == 0 && self.principal.is_none();
        for _ in 0..n.min(self.bas + 1 - haut) {
            let sorti = self.rangs.remove(haut);
            if archive {
                self.passe.ajouter(&sorti);
            }
            self.rangs.insert(self.bas, Rang::neuf(self.cols));
        }
    }

    /// Faire descendre le contenu de la zone à partir de `haut`.
    fn remonter(&mut self, haut: usize, n: usize) {
        for _ in 0..n.min(self.bas + 1 - haut) {
            self.rangs.remove(self.bas);
            self.rangs.insert(haut, Rang::neuf(self.cols));
        }
    }

    fn apres_echap(&mut self, c: char) {
        match c {
            '[' => self.lecture = Lecture::Csi(String::new()),
            ']' | 'P' | '^' | '_' | 'X' => self.lecture = Lecture::Chaine { echap: false },
            '(' | ')' => self.lecture = Lecture::Alphabet,
            '7' => self.sauve = (self.x, self.y),
            '8' => self.aller(self.sauve.0, self.sauve.1),
            'D' => self.descendre(false),
            'E' => {
                self.x = 0;
                self.descendre(false);
            }
            'M' if self.y == self.haut => self.remonter(self.haut, 1),
            'M' => self.y = self.y.saturating_sub(1),
            'c' => {
                self.effacer_rangs(0, self.rangs.len());
                self.aller(0, 0);
            }
            _ => {}
        }
    }

    fn aller(&mut self, x: usize, y: usize) {
        self.x = x.min(self.cols - 1);
        self.y = y.min(self.rangs.len() - 1);
        self.plein = false;
    }

    /// Une séquence `ESC [ … lettre`.
    fn commande(&mut self, params: &str, lettre: char) {
        if let Some(prive) = params.strip_prefix('?') {
            self.mode_prive(prive, lettre);
            return;
        }
        if params.starts_with(['>', '=', '<']) {
            return;
        }
        let nombres: Vec<usize> = params
            .split([';', ':'])
            .map(|p| p.parse().unwrap_or(0))
            .collect();
        let brut = |i: usize| nombres.get(i).copied().unwrap_or(0);
        let n = brut(0).max(1);
        match lettre {
            'A' | 'F' => self.aller(
                if lettre == 'F' { 0 } else { self.x },
                self.y.saturating_sub(n),
            ),
            'B' | 'E' => self.aller(if lettre == 'E' { 0 } else { self.x }, self.y + n),
            'C' => self.aller(self.x + n, self.y),
            'D' => self.aller(self.x.saturating_sub(n), self.y),
            'G' | '`' => self.aller(n - 1, self.y),
            'd' => self.aller(self.x, n - 1),
            'H' | 'f' => self.aller(brut(1).max(1) - 1, n - 1),
            's' => self.sauve = (self.x, self.y),
            'u' => self.aller(self.sauve.0, self.sauve.1),
            'm' => self.style(&nombres),
            'r' => self.zone(n - 1, brut(1)),
            'n' | 'c' => self.repondre(brut(0), lettre),
            'b' => (0..n.min(self.cols)).for_each(|_| self.poser(self.dernier)),
            _ => self.modifier(brut(0), n, lettre),
        }
    }

    /// Les séquences qui effacent ou décalent du texte.
    fn modifier(&mut self, brut: usize, n: usize, lettre: char) {
        let (x, y) = (self.x, self.y);
        match lettre {
            'J' => match brut {
                0 => {
                    self.effacer_cases(x, self.cols);
                    self.effacer_rangs(y + 1, self.rangs.len());
                }
                1 => {
                    self.effacer_rangs(0, y);
                    self.effacer_cases(0, x + 1);
                }
                _ => self.effacer_rangs(0, self.rangs.len()),
            },
            'K' => match brut {
                0 => self.effacer_cases(x, self.cols),
                1 => self.effacer_cases(0, x + 1),
                _ => self.effacer_cases(0, self.cols),
            },
            'X' => self.effacer_cases(x, (x + n).min(self.cols)),
            'P' => {
                let cases = &mut self.rangs[y].cases;
                cases.drain(x..(x + n).min(self.cols));
                cases.resize(self.cols, VIDE);
            }
            '@' => {
                let cases = &mut self.rangs[y].cases;
                cases.splice(x..x, std::iter::repeat_n(VIDE, n.min(self.cols)));
                cases.truncate(self.cols);
            }
            'L' if (self.haut..=self.bas).contains(&y) => self.remonter(y, n),
            'M' if (self.haut..=self.bas).contains(&y) => {
                for _ in 0..n.min(self.bas + 1 - y) {
                    self.rangs.remove(y);
                    self.rangs.insert(self.bas, Rang::neuf(self.cols));
                }
            }
            'S' => self.defiler(self.haut, n),
            'T' => self.remonter(self.haut, n),
            _ => {}
        }
    }

    fn effacer_cases(&mut self, de: usize, a: usize) {
        let rang = &mut self.rangs[self.y];
        rang.reecrit |= rang.cases[de..a].iter().any(|c| c.lettre != ' ');
        rang.cases[de..a].fill(VIDE);
        rang.suite &= a - de < self.cols;
    }

    fn effacer_rangs(&mut self, de: usize, a: usize) {
        for rang in &mut self.rangs[de..a] {
            *rang = Rang::neuf(self.cols);
        }
    }

    fn style(&mut self, nombres: &[usize]) {
        for n in nombres {
            match n {
                0 | 27 => self.inverse = false,
                7 => self.inverse = true,
                // Une couleur sur plusieurs nombres : la suite n'est pas un style.
                38 | 48 => return,
                _ => {}
            }
        }
    }

    fn zone(&mut self, haut: usize, bas: usize) {
        let dernier = self.rangs.len() - 1;
        let bas = if bas == 0 {
            dernier
        } else {
            (bas - 1).min(dernier)
        };
        if haut < bas {
            self.haut = haut;
            self.bas = bas;
            self.aller(0, 0);
        }
    }

    fn repondre(&mut self, brut: usize, lettre: char) {
        match (lettre, brut) {
            ('n', 6) => {
                let place = format!("\u{1b}[{};{}R", self.y + 1, self.x + 1);
                self.reponses.extend(place.into_bytes());
            }
            ('n', 5) => self.reponses.extend(b"\x1b[0n"),
            ('c', 0) => self.reponses.extend(b"\x1b[?1;0c"),
            _ => {}
        }
    }

    fn mode_prive(&mut self, params: &str, lettre: char) {
        let actif = match lettre {
            'h' => true,
            'l' => false,
            _ => return,
        };
        for mode in params.split(';') {
            match mode {
                "1" => self.fleches_application = actif,
                "47" | "1047" | "1049" => self.basculer(actif),
                _ => {}
            }
        }
    }

    fn basculer(&mut self, plein: bool) {
        if plein && self.principal.is_none() {
            let vierge = vec![Rang::neuf(self.cols); self.rangs.len()];
            let garde = std::mem::replace(&mut self.rangs, vierge);
            self.principal = Some((garde, self.x, self.y));
            self.aller(0, 0);
        } else if !plein {
            if let Some((rangs, x, y)) = self.principal.take() {
                self.rangs = rangs;
                self.aller(x, y);
            }
        }
        (self.haut, self.bas) = (0, self.rangs.len() - 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tel_quel(l: &str) -> String {
        l.to_string()
    }

    fn joue(morceaux: &[&str]) -> (Ecran, String) {
        let mut e = Ecran::nouveau(20, 5, false);
        for m in morceaux {
            e.ecrire(m);
        }
        let texte = e.suite(&mut Repere::default(), &tel_quel).lignes.join("\n");
        (e, texte)
    }

    #[test]
    fn une_barre_ne_garde_que_son_dernier_etat() {
        let (e, t) = joue(&[
            "debut\r\n",
            "\r10% [#   ]",
            "\r 50% [##  ]",
            "\r100% [####]\r\nfin",
        ]);
        assert_eq!(t, "debut\n100% [####]\nfin");
        assert_eq!(e.lignes_reecrites(), ["100% [####]"]);
    }

    #[test]
    fn couleurs_titres_et_liens_disparaissent() {
        let (_, t) = joue(&[
            "\u{1b}]0;titre\u{7}\u{1b}[1;32mOK\u{1b}[0m \u{1b}[38;5;7mfini\u{1b}[m",
            "\u{1b}]8;;http://a\u{1b}\\lien\u{1b}]8;;\u{1b}\\",
        ]);
        assert_eq!(t, "OK finilien");
    }

    #[test]
    fn une_sequence_coupee_en_deux_morceaux_est_comprise() {
        let (_, t) = joue(&["abc\u{1b}[", "2", "Dx"]);
        assert_eq!(t, "axc");
    }

    #[test]
    fn une_ligne_trop_large_reste_une_ligne() {
        let longue = "0123456789".repeat(5);
        let (_, t) = joue(&[&longue, "\r\nfin"]);
        assert_eq!(t, format!("{longue}\nfin"));
        // Même passée en partie dans l'historique.
        let (_, t) = joue(&[&longue, "\r\n1\r\n2\r\n3\r\n4"]);
        assert_eq!(t, format!("{longue}\n1\n2\n3\n4"));
    }

    #[test]
    fn une_longue_sortie_garde_son_debut_et_sa_fin() {
        let mut e = Ecran::nouveau(40, 5, true);
        for i in 0..10_000 {
            e.ecrire(&format!("ligne {i}\n"));
        }
        let (tete, manquantes) = e.debut_perdu().expect("des lignes sont tombées");
        assert_eq!(tete[0].trim_end(), "ligne 0");
        assert!(manquantes > 5_000);
        let suite = e.suite(&mut Repere::default(), &tel_quel);
        assert!(suite.sautees > 5_000 && suite.lignes.len() <= QUEUE_LIGNES + 5);
        assert_eq!(suite.lignes[suite.lignes.len() - 2], "ligne 9999");
    }

    #[test]
    fn un_lecteur_ne_recoit_que_ce_qui_a_change() {
        let mut e = Ecran::nouveau(40, 5, true);
        let mut r = Repere::default();
        e.ecrire("un\nNom : ");
        assert_eq!(e.suite(&mut r, &tel_quel).lignes, ["un", "Nom :"]);
        e.ecrire("Ana\nAge : ");
        let s = e.suite(&mut r, &tel_quel);
        assert_eq!(
            (s.communes, s.lignes.join("|")),
            (1, "Nom : Ana|Age :".into())
        );
        // Après défilement, le repère suit les lignes archivées.
        e.ecrire("1\n2\n3\n4\n5\n6");
        let s = e.suite(&mut r, &tel_quel);
        assert_eq!((s.communes, s.sautees), (2, 0));
        assert_eq!(s.lignes.join("|"), "Age : 1|2|3|4|5|6");
    }

    #[test]
    fn un_ecran_efface_se_reecrit_du_debut() {
        let mut e = Ecran::nouveau(40, 8, true);
        let mut r = Repere::default();
        e.ecrire("Menu\n> A\n  B");
        e.suite(&mut r, &tel_quel);
        e.ecrire("\u{1b}[2J\u{1b}[HMenu\n  A\n> B");
        let s = e.suite(&mut r, &tel_quel);
        assert_eq!((s.communes, s.lignes.join("|")), (1, "  A|> B".into()));
        e.ecrire("\u{1b}[2J\u{1b}[H");
        let s = e.suite(&mut r, &tel_quel);
        assert_eq!((s.communes, s.lignes.join("|")), (0, String::new()));
    }

    #[test]
    fn l_ecran_plein_rend_l_ecran_ordinaire_en_partant() {
        let (mut e, t) = joue(&[
            "avant\r\n",
            "\u{1b}[?1049h\u{1b}[?1h\u{1b}[7mOui\u{1b}[0m Non",
        ]);
        assert_eq!(t, "Oui Non");
        assert!(e.plein_ecran() && e.fleches_application());
        assert_eq!(e.surlignes(), ["Oui"]);
        e.ecrire("\u{1b}[?1049lapres");
        let t = e.suite(&mut Repere::default(), &tel_quel).lignes.join("\n");
        assert_eq!(t, "avant\napres");
    }

    #[test]
    fn le_terminal_dit_ou_est_le_curseur() {
        let (mut e, _) = joue(&["ab\r\nc", "\u{1b}[6n"]);
        assert_eq!(e.prendre_reponses(), b"\x1b[2;2R");
        assert!(e.prendre_reponses().is_empty());
        assert_eq!(e.ligne_du_curseur(), "c");
    }

    #[test]
    fn un_caractere_large_occupe_deux_cases() {
        let (e, t) = joue(&["日本 é"]);
        assert_eq!(t, "日本 é");
        assert_eq!(e.x, 6);
    }

    /// N'importe quelle suite d'octets lisible se joue sans paniquer.
    #[test]
    fn des_sequences_absurdes_ne_font_rien_tomber() {
        let mut e = Ecran::nouveau(12, 3, false);
        let lettres = [
            '@', 'A', 'B', 'H', 'J', 'K', 'L', 'M', 'P', 'S', 'T', 'X', 'r', 'd', 'b',
        ];
        for (i, l) in lettres.iter().cycle().take(3_000).enumerate() {
            e.ecrire(&format!(
                "x日\u{1b}[{};{}{l}y\n\u{1b}M",
                i % 17,
                (i * 7) % 23
            ));
            let mut r = Repere::default();
            assert!(!e.suite(&mut r, &tel_quel).lignes.is_empty());
        }
    }
}
