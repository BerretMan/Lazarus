//! Adding someone on Lazarus by their number. My ticket leaves in a WhatsApp message, theirs comes back in the same
//! way: WhatsApp guarantees that the number really is theirs, and the ticket sets the expected key. The relay sees no
//! number.
use crate::base::{Base, Res};
use crate::model::{ConvId, now_ms};
use crate::ticket::{PREFIX, Ticket};
use rusqlite::params;

/// Beyond that, an answer is no longer accepted automatically: it takes a gesture.
const VALIDITY: i64 = 30 * 86_400_000;

pub fn propose(ticket: &str) -> String {
    format!(
        "Let's carry on over on Lazarus, an encrypted messaging app. If you have it, open this conversation in it and tap “Accept”.\n\n{ticket}"
    )
}

pub fn reply(ticket: &str) -> String {
    format!("Accepted, we can talk on Lazarus.\n\n{ticket}")
}

/// Ticket slipped into a message, and the message without it.
pub fn extract(text: &str) -> Option<(Ticket, String)> {
    let (before, rest_part) = text.split_once(PREFIX)?;
    let end = rest_part.find(|c: char| !(c.is_ascii_alphanumeric() || "-_".contains(c))).unwrap_or(rest_part.len());
    let t = Ticket::read(&format!("{PREFIX}{}", &rest_part[..end]))?;
    Some((t, format!("{}{}", before.trim_end(), rest_part[end..].trim_end())))
}

/// Country code of an international number.
fn dialling_code(n: &str) -> &str {
    const TWO: &str = "20 27 30 31 32 33 34 36 39 40 41 43 44 45 46 47 48 49 51 52 53 54 55 56 57 58 60 61 62 63 64 65 66 \
                        81 82 84 86 90 91 92 93 94 95 98";
    let l = match n.get(..2) {
        _ if n.starts_with(['1', '7']) => 1,
        Some(d) if TWO.split(' ').any(|x| x == d) => 2,
        _ => 3,
    };
    n.get(..l).unwrap_or_default()
}

/// Country code of the country set in the system, if it is one where a number is written with a leading zero.
pub fn local_dialling_code() -> Option<&'static str> {
    let l = ["LC_ALL", "LC_TELEPHONE", "LANG"].iter().find_map(|v| std::env::var(v).ok().filter(|t| !t.is_empty()))?;
    dialling_code_of(&l)
}

fn dialling_code_of(language: &str) -> Option<&'static str> {
    const COUNTRY: [(&str, &str); 10] = [
        ("FR", "33"),
        ("BE", "32"),
        ("CH", "41"),
        ("GB", "44"),
        ("DE", "49"),
        ("NL", "31"),
        ("MA", "212"),
        ("DZ", "213"),
        ("SE", "46"),
        ("AU", "61"),
    ];
    let p = language.split('.').next()?.split_once('_')?.1;
    COUNTRY.iter().find(|x| x.0 == p).map(|x| x.1)
}

/// Like `number`, for someone we know nothing about: without a country code, that of the country set in the system.
pub fn number_here(typed_input: &str) -> Option<String> {
    number(typed_input, local_dialling_code().unwrap_or_default())
}

/// Digits of a number, country code included. Without a “+”, it is read as a number from the same country as
/// `mine_one`.
pub fn number(typed_input: &str, mine_one: &str) -> Option<String> {
    let s = typed_input.replace("(0)", "");
    let s: String = s.chars().filter(|c| !c.is_whitespace() && !".-()/".contains(*c)).collect();
    let country = dialling_code(mine_one);
    let n = if let Some(n) = s.strip_prefix('+').or_else(|| s.strip_prefix("00")) {
        // “+33 06…”: this zero is only written inside the country.
        match n.get(..2) {
            Some(p @ ("31" | "32" | "33" | "41" | "44" | "49")) if n[2..].starts_with('0') => format!("{p}{}", &n[3..]),
            _ => n.to_string(),
        }
    } else if let Some(n) = s.strip_prefix('0').filter(|_| !country.is_empty()) {
        // Italy keeps its zero.
        if country == "39" { format!("39{s}") } else { format!("{country}{n}") }
    } else if country == "1" && s.len() == 10 {
        format!("1{s}")
    } else {
        return None;
    };
    (n.bytes().all(|b| b.is_ascii_digit()) && !n.starts_with('0') && (8..=15).contains(&n.len())).then_some(n)
}

impl Base {
    pub fn note_invitation(&self, c: &ConvId) -> Res<()> {
        let sql = "INSERT OR REPLACE INTO invitations VALUES(?1,?2,?3)";
        self.cx.execute(sql, params![c.network.key(), c.id, now_ms()]).map(drop)
    }

    /// I invited this person not long ago, and they haven't answered yet.
    pub fn pending_invitation(&self, c: &ConvId) -> Res<bool> {
        let sql = "SELECT EXISTS(SELECT 1 FROM invitations WHERE reseau=?1 AND conv=?2 AND date>?3)";
        self.cx.query_row(sql, params![c.network.key(), c.id, now_ms() - VALIDITY], |r| r.get(0))
    }

    pub fn forget_invitation(&self, c: &ConvId) -> Res<()> {
        self.cx.execute("DELETE FROM invitations WHERE reseau=?1 AND conv=?2", params![c.network.key(), c.id]).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn country_of_the_system() {
        assert_eq!(dialling_code_of("fr_FR.UTF-8"), Some("33"));
        assert_eq!(dialling_code_of("fr_BE"), Some("32"));
        assert_eq!((dialling_code_of("C.UTF-8"), dialling_code_of("en_US.UTF-8")), (None, None));
    }

    #[test]
    fn numbers() {
        for (s, mine_one, expected) in [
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
            // Without a known country code, guessing would send the invitation to a stranger.
            ("06 12 34 56 78", "", None),
            ("612345678", "33600000000", None),
            ("+33 6 12", "", None),
            ("+33 6 12 34 AB 78", "", None),
            ("", "33600000000", None),
        ] {
            assert_eq!(number(s, mine_one).as_deref(), expected, "{s} / {mine_one}");
        }
    }

    #[test]
    fn ticket_in_a_message() {
        let t = Ticket {
            relay: "https://relais.example".into(),
            mailbox: [1; 16],
            repository: [2; 32],
            fingerprint: [3; 32],
            name: "Zoé".into(),
        };
        for m in [propose(&t.write()), reply(&t.write())] {
            let (read_it, remainder) = extract(&m).unwrap();
            assert!(read_it == t && !remainder.contains(PREFIX) && !remainder.ends_with('\n'));
        }
        assert_eq!(extract(&format!("{}, voilà", t.write())).unwrap().1, ", voilà");
        assert!(extract("nothing here").is_none() && extract("lazarus1:abc").is_none());
    }
}
