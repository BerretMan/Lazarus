//! Ajouter quelqu'un sur Lazarus par son numéro. Mon ticket part dans un message WhatsApp, le sien revient de même :
//! WhatsApp garantit que le numéro est bien le sien, et le ticket fixe la clé attendue. Le relais ne voit aucun numéro.
use crate::base::{Base, Res};
use crate::modele::{IdConv, maintenant};
use crate::ticket::{PREFIXE, Ticket};
use rusqlite::params;

/// Au-delà, une réponse n'est plus acceptée d'office : il faut un geste.
const VALIDITE: i64 = 30 * 86_400_000;

pub fn proposer(ticket: &str) -> String {
    format!(
        "Je te propose de continuer sur Lazarus, une messagerie chiffrée. Si tu l'as, ouvre cette conversation dedans et touche « Accepter ».\n\n{ticket}"
    )
}

pub fn repondre(ticket: &str) -> String {
    format!("C'est accepté, on peut se parler sur Lazarus.\n\n{ticket}")
}

/// Ticket glissé dans un message, et le message sans lui.
pub fn extraire(texte: &str) -> Option<(Ticket, String)> {
    let (avant, suite) = texte.split_once(PREFIXE)?;
    let fin = suite.find(|c: char| !(c.is_ascii_alphanumeric() || "-_".contains(c))).unwrap_or(suite.len());
    let t = Ticket::lire(&format!("{PREFIXE}{}", &suite[..fin]))?;
    Some((t, format!("{}{}", avant.trim_end(), suite[fin..].trim_end())))
}

/// Indicatif d'un numéro international.
fn indicatif(n: &str) -> &str {
    const DEUX: &str = "20 27 30 31 32 33 34 36 39 40 41 43 44 45 46 47 48 49 51 52 53 54 55 56 57 58 60 61 62 63 64 65 66 \
                        81 82 84 86 90 91 92 93 94 95 98";
    let l = match n.get(..2) {
        _ if n.starts_with(['1', '7']) => 1,
        Some(d) if DEUX.split(' ').any(|x| x == d) => 2,
        _ => 3,
    };
    n.get(..l).unwrap_or_default()
}

/// Chiffres d'un numéro, indicatif compris. Sans « + », il est lu comme un numéro du même pays que `mien`.
pub fn numero(saisie: &str, mien: &str) -> Option<String> {
    let s = saisie.replace("(0)", "");
    let s: String = s.chars().filter(|c| !c.is_whitespace() && !".-()/".contains(*c)).collect();
    let pays = indicatif(mien);
    let n = if let Some(n) = s.strip_prefix('+').or_else(|| s.strip_prefix("00")) {
        // « +33 06… » : ce zéro ne s'écrit qu'à l'intérieur du pays.
        match n.get(..2) {
            Some(p @ ("31" | "32" | "33" | "41" | "44" | "49")) if n[2..].starts_with('0') => format!("{p}{}", &n[3..]),
            _ => n.to_string(),
        }
    } else if let Some(n) = s.strip_prefix('0').filter(|_| !pays.is_empty()) {
        // L'Italie garde son zéro.
        if pays == "39" { format!("39{s}") } else { format!("{pays}{n}") }
    } else if pays == "1" && s.len() == 10 {
        format!("1{s}")
    } else {
        return None;
    };
    (n.bytes().all(|b| b.is_ascii_digit()) && !n.starts_with('0') && (8..=15).contains(&n.len())).then_some(n)
}

impl Base {
    pub fn noter_invitation(&self, c: &IdConv) -> Res<()> {
        let sql = "INSERT OR REPLACE INTO invitations VALUES(?1,?2,?3)";
        self.cx.execute(sql, params![c.reseau.cle(), c.id, maintenant()]).map(drop)
    }

    /// J'ai invité cette personne il y a peu, et elle n'a pas encore répondu.
    pub fn invitation_en_attente(&self, c: &IdConv) -> Res<bool> {
        let sql = "SELECT EXISTS(SELECT 1 FROM invitations WHERE reseau=?1 AND conv=?2 AND date>?3)";
        self.cx.query_row(sql, params![c.reseau.cle(), c.id, maintenant() - VALIDITE], |r| r.get(0))
    }

    pub fn oublier_invitation(&self, c: &IdConv) -> Res<()> {
        self.cx.execute("DELETE FROM invitations WHERE reseau=?1 AND conv=?2", params![c.reseau.cle(), c.id]).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeros() {
        for (s, mien, attendu) in [
            ("06 12 34 56 78", "33600000000", Some("33612345678")),
            ("+33 (0)6.12.34.56.78", "", Some("33612345678")),
            ("0033612345678", "", Some("33612345678")),
            ("+33 06 12 34 56 78", "", Some("33612345678")),
            ("+39 06 1234 5678", "", Some("390612345678")),
            ("+1 (415) 555-0100", "33600000000", Some("14155550100")),
            ("415 555 0100", "14155550199", Some("14155550100")),
            ("0470 12 34 56", "32470000000", Some("32470123456")),
            ("0612 345678", "212600000000", Some("212612345678")),
            ("06 1234 5678", "390600000000", Some("390612345678")),
            // Sans indicatif connu, deviner enverrait l'invitation à un inconnu.
            ("06 12 34 56 78", "", None),
            ("612345678", "33600000000", None),
            ("+33 6 12", "", None),
            ("+33 6 12 34 AB 78", "", None),
            ("", "33600000000", None),
        ] {
            assert_eq!(numero(s, mien).as_deref(), attendu, "{s} / {mien}");
        }
    }

    #[test]
    fn ticket_dans_un_message() {
        let t = Ticket { relais: "https://relais.example".into(), boite: [1; 16], depot: [2; 32], empreinte: [3; 32], nom: "Zoé".into() };
        for m in [proposer(&t.ecrire()), repondre(&t.ecrire())] {
            let (lu, reste) = extraire(&m).unwrap();
            assert!(lu == t && !reste.contains(PREFIXE) && !reste.ends_with('\n'));
        }
        assert_eq!(extraire(&format!("{}, voilà", t.ecrire())).unwrap().1, ", voilà");
        assert!(extraire("rien ici").is_none() && extraire("lazarus1:abc").is_none());
    }
}
