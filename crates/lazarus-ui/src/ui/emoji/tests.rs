use super::*;

fn sequences(t: &str) -> Vec<&str> {
    split_up(t).into_iter().map(|m| &t[m.bytes]).collect()
}

#[test]
fn whole_sequences() {
    for s in ["🇫🇷", "👍🏽", "👩‍💻", "👨‍👩‍👧‍👦", "❤️", "❤️‍🔥", "1️⃣", "#️⃣", "🏴󠁧󠁢󠁥󠁮󠁧󠁿", "👩🏽‍❤️‍💋‍👨🏿", "🏳️‍🌈"]
    {
        assert_eq!(sequences(s), [s], "{s}");
        assert_eq!(sequences(&format!("a{s}b{s}")), [s, s], "{s}");
    }
    assert_eq!(sequences("🇫🇷🇧🇪👍👍🏿"), ["🇫🇷", "🇧🇪", "👍", "👍🏿"]);
    // Without FE0F, as some apps send them.
    assert_eq!(sequences("❤ 🏳‍🌈"), ["❤", "🏳‍🌈"]);
}

#[test]
fn text_left_as_text() {
    for s in ["", "12 # * 3", "Lazarus © 2026 ™", "❤\u{FE0E}", "☎\u{FE0E}", "→ ✔ ♀", "🇫", "é à ñ 日本", "\u{FE0F}\u{200D}"]
    {
        assert_eq!(sequences(s), Vec::<&str>::new(), "{s}");
    }
    assert_eq!(sequences("©️ ✔️"), ["©️", "✔️"]);
}

#[test]
fn unknown_sequence_shown_in_pieces() {
    assert_eq!(sequences("🍕\u{200D}🚗"), ["🍕", "🚗"]);
}

#[test]
fn big_emojis() {
    for (t, big) in [("👍", true), ("❤️ 🇫🇷👩‍💻", true), ("😂😂😂😂", false), ("ok 👍", false), ("", false), ("1", false)]
    {
        assert_eq!(only_ones(t), big, "{t}");
    }
}

/// egui context without a window, with the real fonts.
fn with_ui(mut f: impl FnMut(&mut egui::Ui)) {
    let ctx = Context::default();
    crate::ui::theme::apply(&ctx);
    for _ in 0..2 {
        let _ = ctx.run_ui(Default::default(), |ui| f(ui));
    }
}

#[test]
fn layout_keeps_the_text() {
    let t = "Trop bien 😂🔥 on fête ça ? 🎉👍🏽 ❤️ 🇫🇷 👩‍💻\nfin 1️⃣";
    with_ui(|ui| {
        let x = text(ui.ctx(), t, FontId::proportional(15.0), Color32::WHITE, TextWrapping::wrap_at_width(150.0));
        assert_eq!(x.galley.text(), t);
        assert_eq!(x.points.len(), 8);
        // One glyph per character: otherwise, cursor and selection would be shifted.
        let n: usize = x.galley.rows.iter().map(|r| r.glyphs.len() + r.ends_with_newline as usize).sum();
        assert_eq!(n, t.chars().count());
        assert!(x.galley.size().x <= 150.0 && x.points.iter().all(|(p, _)| p.x < 150.0));
        // A click falls before or after a sequence, never inside.
        let edges = ranks(t);
        for r in &x.galley.rows {
            for x100 in 0..1500 {
                let c = x.galley.cursor_from_pos(vec2(x100 as f32 / 10.0, r.rect().center().y)).index.0;
                assert!(!edges.iter().any(|m| m.start < c && c < m.end), "cursor in the middle of an emoji: {c}");
            }
        }
    });
}

#[test]
fn broken_line() {
    with_ui(|ui| {
        let x = text(ui.ctx(), "👩‍💻👩‍💻👩‍💻👩‍💻👩‍💻", FontId::proportional(15.0), Color32::WHITE, TextWrapping::truncate_at_width(70.0));
        let end = x.galley.rows[0].glyphs.last().unwrap();
        assert!(x.galley.elided && end.chr == '…' && end.advance_width > 5.0, "{end:?}");
        assert!((1..5).contains(&x.points.len()) && x.galley.size().x <= 70.0);
    });
}

#[test]
fn insertion_at_the_cursor() {
    let ctx = Context::default();
    let mut t = String::from("été !");
    let mut e = egui::text_edit::TextEditState::default();
    e.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(3))));
    e.store(&ctx, field_id());
    insert_into(&ctx, &mut t, "🇫🇷");
    insert_into(&ctx, &mut t, "👍🏽");
    assert_eq!(t, "été🇫🇷👍🏽 !");
    // A cursor left beyond a shortened text doesn't cause a panic.
    t = "a".into();
    insert_into(&ctx, &mut t, "❤️");
    assert_eq!(t, "a❤️");
}

#[test]
fn search_in_english_and_french() {
    let r = |q: &str| selector::search(q).into_iter().map(|i| CATALOGUE.profiles[i as usize].rest_part).collect::<Vec<_>>();
    assert_eq!(r("red heart")[0], "❤️");
    assert!(r("thumb").contains(&"👍") && r("party").contains(&"🎉"));
    assert_eq!(r("coeur rouge")[0], "❤️");
    assert_eq!(r("COEUR rouge"), r("cœur rouge"));
    assert_eq!(r("france")[0], "🇫🇷");
    assert!(r("fete").contains(&"🎉") && r("fête").contains(&"🎉"));
    assert!(r("pouce").contains(&"👍"));
    assert!(r("zzzz").is_empty());
}

#[test]
fn all_drawings() {
    assert!(CATALOGUE.profiles.len() > 3900);
    for (i, f) in CATALOGUE.profiles.iter().enumerate() {
        assert!(f.category.is_none() || !f.name.is_empty(), "no name: {}", f.rest_part);
        // All of them would take long in debug: one in twenty is enough to detect a badly read font.
        if i % 20 == 0 {
            let image = drawing::give_back(f.glyph, 24).unwrap_or_else(|| panic!("no drawing: {}", f.rest_part));
            assert!(image.pixels.iter().any(|p| p.a() > 200), "empty: {}", f.rest_part);
        }
    }
}
