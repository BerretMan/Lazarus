use super::*;

fn suites(t: &str) -> Vec<&str> {
    decouper(t).into_iter().map(|m| &t[m.octets]).collect()
}

#[test]
fn suites_entieres() {
    for s in ["🇫🇷", "👍🏽", "👩‍💻", "👨‍👩‍👧‍👦", "❤️", "❤️‍🔥", "1️⃣", "#️⃣", "🏴󠁧󠁢󠁥󠁮󠁧󠁿", "👩🏽‍❤️‍💋‍👨🏿", "🏳️‍🌈"]
    {
        assert_eq!(suites(s), [s], "{s}");
        assert_eq!(suites(&format!("a{s}b{s}")), [s, s], "{s}");
    }
    assert_eq!(suites("🇫🇷🇧🇪👍👍🏿"), ["🇫🇷", "🇧🇪", "👍", "👍🏿"]);
    // Sans FE0F, comme l'envoient certaines applis.
    assert_eq!(suites("❤ 🏳‍🌈"), ["❤", "🏳‍🌈"]);
}

#[test]
fn texte_laisse_en_texte() {
    for s in ["", "12 # * 3", "Lazarus © 2026 ™", "❤\u{FE0E}", "☎\u{FE0E}", "→ ✔ ♀", "🇫", "é à ñ 日本", "\u{FE0F}\u{200D}"]
    {
        assert_eq!(suites(s), Vec::<&str>::new(), "{s}");
    }
    assert_eq!(suites("©️ ✔️"), ["©️", "✔️"]);
}

#[test]
fn suite_inconnue_montree_en_morceaux() {
    assert_eq!(suites("🍕\u{200D}🚗"), ["🍕", "🚗"]);
}

#[test]
fn grands_emojis() {
    for (t, grand) in [("👍", true), ("❤️ 🇫🇷👩‍💻", true), ("😂😂😂😂", false), ("ok 👍", false), ("", false), ("1", false)]
    {
        assert_eq!(seuls(t), grand, "{t}");
    }
}

/// Contexte egui sans fenêtre, avec les vraies polices.
fn avec_ui(mut f: impl FnMut(&mut egui::Ui)) {
    let ctx = Context::default();
    crate::ui::theme::apply(&ctx);
    for _ in 0..2 {
        let _ = ctx.run_ui(Default::default(), |ui| f(ui));
    }
}

#[test]
fn mise_en_page_garde_le_texte() {
    let t = "Trop bien 😂🔥 on fête ça ? 🎉👍🏽 ❤️ 🇫🇷 👩‍💻\nfin 1️⃣";
    avec_ui(|ui| {
        let x = texte(ui.ctx(), t, FontId::proportional(15.0), Color32::WHITE, TextWrapping::wrap_at_width(150.0));
        assert_eq!(x.galley.text(), t);
        assert_eq!(x.points.len(), 8);
        // Un glyphe par caractère : sans cela, curseur et sélection seraient décalés.
        let n: usize = x.galley.rows.iter().map(|r| r.glyphs.len() + r.ends_with_newline as usize).sum();
        assert_eq!(n, t.chars().count());
        assert!(x.galley.size().x <= 150.0 && x.points.iter().all(|(p, _)| p.x < 150.0));
        // Un clic tombe avant ou après une suite, jamais dedans.
        let bords = rangs(t);
        for r in &x.galley.rows {
            for x100 in 0..1500 {
                let c = x.galley.cursor_from_pos(vec2(x100 as f32 / 10.0, r.rect().center().y)).index.0;
                assert!(!bords.iter().any(|m| m.start < c && c < m.end), "curseur au milieu d'un emoji : {c}");
            }
        }
    });
}

#[test]
fn ligne_coupee() {
    avec_ui(|ui| {
        let x = texte(ui.ctx(), "👩‍💻👩‍💻👩‍💻👩‍💻👩‍💻", FontId::proportional(15.0), Color32::WHITE, TextWrapping::truncate_at_width(70.0));
        let fin = x.galley.rows[0].glyphs.last().unwrap();
        assert!(x.galley.elided && fin.chr == '…' && fin.advance_width > 5.0, "{fin:?}");
        assert!((1..5).contains(&x.points.len()) && x.galley.size().x <= 70.0);
    });
}

#[test]
fn insertion_au_curseur() {
    let ctx = Context::default();
    let mut t = String::from("été !");
    let mut e = egui::text_edit::TextEditState::default();
    e.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(3))));
    e.store(&ctx, id_champ());
    inserer(&ctx, &mut t, "🇫🇷");
    inserer(&ctx, &mut t, "👍🏽");
    assert_eq!(t, "été🇫🇷👍🏽 !");
    // Un curseur resté au-delà d'un texte raccourci ne fait pas paniquer.
    t = "a".into();
    inserer(&ctx, &mut t, "❤️");
    assert_eq!(t, "a❤️");
}

#[test]
fn recherche_en_francais() {
    let r = |q: &str| selecteur::chercher(q).into_iter().map(|i| CATALOGUE.fiches[i as usize].suite).collect::<Vec<_>>();
    assert_eq!(r("coeur rouge")[0], "❤️");
    assert_eq!(r("COEUR rouge"), r("cœur rouge"));
    assert_eq!(r("france")[0], "🇫🇷");
    assert!(r("fete").contains(&"🎉") && r("fête").contains(&"🎉"));
    assert!(r("pouce").contains(&"👍"));
    assert!(r("zzzz").is_empty());
}

#[test]
fn tous_les_dessins() {
    assert!(CATALOGUE.fiches.len() > 3900);
    for (i, f) in CATALOGUE.fiches.iter().enumerate() {
        assert!(f.categorie.is_none() || !f.nom.is_empty(), "sans nom : {}", f.suite);
        // Tous seraient longs en debug : un sur vingt suffit à détecter une police mal lue.
        if i % 20 == 0 {
            let image = dessin::rendre(f.glyphe, 24).unwrap_or_else(|| panic!("sans dessin : {}", f.suite));
            assert!(image.pixels.iter().any(|p| p.a() > 200), "vide : {}", f.suite);
        }
    }
}
