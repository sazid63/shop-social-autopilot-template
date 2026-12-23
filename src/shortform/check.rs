//! Checks for one short-form script.
#![allow(dead_code)]
use crate::models::{ShortForm, VideoConcept};
use crate::shortform::{rules, SHORT_PLATFORMS};

/// Words that are in almost every product page name, so they never count as "the product".
const GENERIC_PRODUCT_WORDS: &[&str] = &[
    "serum", "cream", "toner", "mask", "masks", "essence", "pads", "glass", "skin", "korean",
    "beauty", "gel", "cleanser", "sunscreen", "ampoule", "set", "pack", "mini", "with", "and",
    "for",
];

/// Phrases a caption ask must not use (the link goes in the pinned comment / bio, not here).
const BAD_ASK_PHRASES: &[&str] = &["for the link", "link in comments", "comment for link"];

fn word_count(s: &str) -> usize {
    s.split_whitespace().count()
}

/// Whole-word, case-insensitive match (both sides are lowercased first).
fn has_word(hay: &str, needle: &str) -> bool {
    let hay = hay.to_lowercase();
    let needle = needle.trim().to_lowercase();
    if needle.is_empty() {
        return false;
    }
    let mut start = 0;
    while let Some(i) = hay[start..].find(&needle) {
        let s = start + i;
        let e = s + needle.len();
        let before_ok = hay[..s].chars().next_back().is_none_or(|c| !c.is_alphanumeric());
        let after_ok = hay[e..].chars().next().is_none_or(|c| !c.is_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        start = s + hay[s..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// Words (4+ letters, not generic) from the last segment of the concept's target path.
fn product_words(c: &VideoConcept) -> Vec<String> {
    let seg = c.target_path.split('/').filter(|s| !s.trim().is_empty()).next_back().unwrap_or("");
    let seg = seg.split(['?', '#']).next().unwrap_or("");
    let mut out: Vec<String> = Vec::new();
    for w in seg.split('-') {
        let w = w.trim().to_lowercase();
        if w.chars().count() >= 4
            && w.chars().all(char::is_alphabetic)
            && !GENERIC_PRODUCT_WORDS.contains(&w.as_str())
            && !out.contains(&w)
        {
            out.push(w);
        }
    }
    out
}

fn mentions_product(text: &str, words: &[String]) -> bool {
    words.iter().any(|w| has_word(text, w))
}

/// Trim everything, fix hashtags, drop empty shots, clear voices of no-voice formats.
fn tidy(sf: &mut ShortForm) {
    fn t(s: &mut String) {
        let n = s.trim();
        if n.len() != s.len() {
            *s = n.to_string();
        }
    }
    for s in [
        &mut sf.platform,
        &mut sf.format,
        &mut sf.hook_pattern,
        &mut sf.hook,
        &mut sf.first_visual,
        &mut sf.opens_with,
        &mut sf.cta,
        &mut sf.caption_first_line,
        &mut sf.caption,
        &mut sf.ask,
        &mut sf.comment_question,
        &mut sf.save_reason,
        &mut sf.comment_reply,
    ] {
        t(s);
    }
    for shot in &mut sf.shots {
        t(&mut shot.voice);
        t(&mut shot.on_screen);
        t(&mut shot.footage_query);
        t(&mut shot.image_prompt);
    }
    sf.shots.retain(|s| !(s.on_screen.is_empty() && s.voice.is_empty()));
    if let Some(sp) = sf.split.as_mut() {
        t(&mut sp.left_label);
        t(&mut sp.right_label);
        t(&mut sp.left_prompt);
        t(&mut sp.right_prompt);
    }
    for p in &mut sf.products {
        t(p);
    }
    // Only real product pages have a product photo (guides and lists do not).
    sf.products.retain(|p| p.starts_with("/products/"));
    // The first second must show the striking visual: the first shot's picture is that visual.
    if !sf.first_visual.is_empty() {
        if let Some(first) = sf.shots.first_mut() {
            if !first.image_prompt.to_lowercase().contains(&sf.first_visual.to_lowercase()) {
                first.image_prompt = format!("{}, vertical photo, real skin texture, no text, no logos", sf.first_visual);
            }
        }
    }
    let mut tags: Vec<String> = Vec::new();
    for h in &sf.hashtags {
        let h = h.trim();
        if h.is_empty() || h == "#" {
            continue;
        }
        let h = if h.starts_with('#') { h.to_string() } else { format!("#{h}") };
        if !tags.iter().any(|x| x.to_lowercase() == h.to_lowercase()) {
            tags.push(h);
        }
    }
    sf.hashtags = tags;
}

/// Tidy (trim, add '#' to tags, drop empty shots) then check. Err = every problem found,
/// in plain English, so they can be sent back to the LLM for a retry.
pub fn check(sf: &mut ShortForm, c: &VideoConcept) -> Result<(), Vec<String>> {
    tidy(sf);
    let mut errs: Vec<String> = Vec::new();

    // Platform, format and hook pattern must exist: stop early if not.
    if !SHORT_PLATFORMS.contains(&sf.platform.as_str()) {
        return Err(vec![format!(
            "platform \"{}\" is not one of: {}",
            sf.platform,
            SHORT_PLATFORMS.join(", ")
        )]);
    }
    let platform = sf.platform.clone();
    let fmt = rules::format(&platform, &sf.format);
    let pat = rules::pattern(&platform, &sf.hook_pattern);
    if fmt.is_none() {
        errs.push(format!("format \"{}\" is not a {} format", sf.format, platform));
    }
    if pat.is_none() {
        errs.push(format!("hook pattern \"{}\" is not a {} hook pattern", sf.hook_pattern, platform));
    }
    let Some(f) = fmt else {
        return Err(errs);
    };
    if pat.is_none() {
        return Err(errs);
    }

    if f.no_voice {
        sf.no_voice = true;
        for s in &mut sf.shots {
            s.voice.clear();
        }
    }
    let tiktok = platform == "tiktok";

    // Hook.
    let hw = word_count(&sf.hook);
    if tiktok && sf.format == "texture" {
        if !(3..=5).contains(&hw) {
            errs.push(format!("hook has {hw} words, use 3-5 for a texture clip"));
        }
    } else if !(2..=8).contains(&hw) {
        errs.push(format!("hook has {hw} words, use 2-8"));
    }

    // Shots.
    let n = sf.shots.len();
    if n < f.min_shots || n > f.max_shots {
        errs.push(format!("{n} shots, use {}-{}", f.min_shots, f.max_shots));
    }
    for (i, s) in sf.shots.iter().enumerate() {
        let w = word_count(&s.on_screen);
        if !(1..=8).contains(&w) {
            errs.push(format!("shot {} on-screen text has {w} words, use 1-8", i + 1));
        }
        if s.image_prompt.is_empty() {
            errs.push(format!("shot {} has no image_prompt", i + 1));
        }
    }
    if sf.first_visual.is_empty() {
        errs.push("first_visual is empty: describe the striking first-second picture".to_string());
    }

    // Voice length.
    if !sf.no_voice {
        let total = word_count(&sf.hook)
            + sf.shots.iter().map(|s| word_count(&s.voice)).sum::<usize>()
            + word_count(&sf.cta);
        let (lo, hi) = rules::voice_words(f);
        if total < lo || total > hi {
            errs.push(format!("spoken text has {total} words (hook + shots + cta), use {lo}-{hi}"));
        }
    }

    // Split screen.
    if f.needs_split {
        match &sf.split {
            None => errs.push("split is missing: this format needs a split-screen first shot".to_string()),
            Some(sp) => {
                for (name, v) in [
                    ("left_label", &sp.left_label),
                    ("right_label", &sp.right_label),
                    ("left_prompt", &sp.left_prompt),
                    ("right_prompt", &sp.right_prompt),
                ] {
                    if v.is_empty() {
                        errs.push(format!("split {name} is empty"));
                    }
                }
                for (name, v) in [("left_label", &sp.left_label), ("right_label", &sp.right_label)] {
                    let w = word_count(v);
                    if w > 2 {
                        errs.push(format!("split {name} has {w} words, use 1-2"));
                    }
                }
            }
        }
    }

    // Products.
    let np = sf.products.len();
    if f.max_products > 0 && (np < f.min_products || np > f.max_products) {
        errs.push(format!("{np} product pages, use {}-{} paths that start with /products/ from the list", f.min_products, f.max_products));
    }
    for p in &sf.products {
        if !p.starts_with('/') {
            errs.push(format!("product path \"{p}\" must start with \"/\""));
        }
    }

    // Caption first line.
    let pw = product_words(c);
    let first = sf.caption_first_line.to_lowercase();
    let has_search = rules::SEARCH_WORDS.iter().any(|w| first.contains(&w.to_lowercase()));
    if !has_search && !(!pw.is_empty() && mentions_product(&first, &pw)) {
        errs.push(
            "caption_first_line needs a search word (like skin care, Korean skincare) or the product name"
                .to_string(),
        );
    }

    // Ask.
    if sf.ask.is_empty() {
        errs.push("ask is empty: give one clear ask".to_string());
    } else {
        let la = sf.ask.to_lowercase();
        if sf.ask.chars().count() > 90 {
            errs.push(format!("ask has {} characters, use at most 90", sf.ask.chars().count()));
        }
        if BAD_ASK_PHRASES.iter().any(|p| la.contains(p)) || has_word(&la, "dm") {
            errs.push("ask must not promise a link or a DM (for the link, dm, link in comments)".to_string());
        }
    }

    // Hashtags.
    let nh = sf.hashtags.len();
    if !(3..=5).contains(&nh) {
        errs.push(format!("{nh} hashtags, use 3-5"));
    }
    for h in &sf.hashtags {
        let body = h.trim_start_matches('#');
        if rules::GENERIC_TAGS.iter().any(|g| g.trim_start_matches('#').eq_ignore_ascii_case(body)) {
            errs.push(format!("hashtag {h} is too generic, use a specific one"));
        }
        if !h.starts_with('#') || body.is_empty() || !body.chars().all(char::is_alphanumeric) {
            errs.push(format!("hashtag {h} must be # followed by letters or digits only"));
        }
    }

    // Comment question and save reason.
    if sf.comment_question.is_empty() {
        errs.push("comment_question is empty".to_string());
    } else if !sf.comment_question.ends_with('?') {
        errs.push("comment_question must end with ?".to_string());
    }
    if !matches!(sf.save_reason.as_str(), "steps" | "list" | "warning") {
        errs.push(format!("save_reason \"{}\" must be steps, list or warning", sf.save_reason));
    }

    // TikTok only.
    if tiktok {
        if !matches!(sf.opens_with.as_str(), "result" | "question" | "mistake") {
            errs.push(format!("opens_with \"{}\" must be result, question or mistake", sf.opens_with));
        }
        if !pw.is_empty() {
            if mentions_product(&sf.hook, &pw) {
                errs.push("hook names the product: name it only in the pinned comment reply".to_string());
            }
            if sf.shots.first().is_some_and(|s| mentions_product(&s.on_screen, &pw)) {
                errs.push("first shot on-screen text names the product: name it only in the pinned comment reply".to_string());
            }
        }
        if sf.comment_reply.is_empty() {
            errs.push("comment_reply is empty: write the pinned reply that names the product".to_string());
        } else if !pw.is_empty() && !mentions_product(&sf.comment_reply, &pw) {
            errs.push("comment_reply must name the product".to_string());
        }
    }

    // Series.
    if sf.format == "series" {
        if sf.series_part < 1 {
            errs.push("series_part must be 1 or more".to_string());
        }
        if !sf.hook.to_lowercase().contains("part") {
            errs.push("series hook must contain \"part\" (like \"Skin care 101, part 2\")".to_string());
        }
    }

    // Honesty and strong actives, over everything that is shown, said or posted.
    let mut texts: Vec<(&str, String)> = vec![
        ("hook", sf.hook.clone()),
        ("first_visual", sf.first_visual.clone()),
        ("cta", sf.cta.clone()),
        ("caption_first_line", sf.caption_first_line.clone()),
        ("caption", sf.caption.clone()),
        ("ask", sf.ask.clone()),
        ("comment_reply", sf.comment_reply.clone()),
    ];
    for s in &sf.shots {
        texts.push(("shot voice", s.voice.clone()));
        texts.push(("shot on-screen text", s.on_screen.clone()));
    }
    for (name, text) in &texts {
        let lower = text.to_lowercase();
        for p in rules::DISHONEST_PHRASES {
            let pl = p.trim().to_lowercase();
            if pl.is_empty() {
                continue;
            }
            let whole = matches!(pl.as_str(), "cure" | "cures" | "doctor");
            let hit = if whole { has_word(&lower, &pl) } else { lower.contains(&pl) };
            if hit {
                errs.push(format!("{name} uses \"{p}\": no invented results, reviews, expert titles or medical claims"));
            }
        }
    }
    let mut strong: Vec<&str> = Vec::new();
    for (_, text) in &texts {
        for a in rules::STRONG_ACTIVES {
            if has_word(text, a) && !strong.contains(a) {
                strong.push(a);
            }
        }
    }
    if !strong.is_empty() && !sf.caption.to_lowercase().contains("patch test") {
        errs.push(format!(
            "caption must suggest a patch test because it mentions a strong active ({})",
            strong.join(", ")
        ));
    }

    // Caption size and links.
    let all = format!("{}{}{}", sf.caption_first_line, sf.caption, sf.ask);
    if all.chars().count() > 1500 {
        errs.push(format!("caption_first_line + caption + ask have {} characters, use at most 1500", all.chars().count()));
    }
    let la = all.to_lowercase();
    if la.contains("http") || la.contains("www.") {
        errs.push("no links (http, www.) in the caption or ask".to_string());
    }

    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs)
    }
}

/// TikTok pre-post checklist lines for the hand-posting batch, e.g.
/// "[x] First second shows a mistake". One line per check.
pub fn tiktok_checklist(sf: &ShortForm) -> Vec<String> {
    fn line(ok: bool, text: String) -> String {
        format!("{} {text}", if ok { "[x]" } else { "[ ]" })
    }
    vec![
        line(
            matches!(sf.opens_with.as_str(), "result" | "question" | "mistake"),
            format!("First second shows a {}", sf.opens_with),
        ),
        line(
            matches!(sf.save_reason.as_str(), "steps" | "list" | "warning"),
            format!("Reason to save: {}", sf.save_reason),
        ),
        line(
            sf.comment_question.trim().ends_with('?'),
            format!("One small question for comments: {}", sf.comment_question),
        ),
        line(
            !sf.comment_reply.trim().is_empty(),
            format!("Product named only in the pinned reply: {}", sf.comment_reply),
        ),
        "[ ] Add a trending sound that fits (TikTok Studio)".to_string(),
        "[ ] Post the pinned comment reply right after posting".to_string(),
        "[ ] After 48 h: if saves are 1%+ of views, make a follow-up (part 2)".to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Shot, SplitShot};

    fn shot(voice: &str, on: &str) -> Shot {
        Shot {
            voice: voice.into(),
            on_screen: on.into(),
            footage_query: "skincare".into(),
            image_prompt: "close up of a glossy serum drop on a clean dark cloth".into(),
        }
    }

    fn concept() -> VideoConcept {
        let mut c = VideoConcept::new("beauty");
        c.target_path = "/products/samplebrand-heartleaf-toner".into();
        c
    }

    fn tiktok() -> ShortForm {
        ShortForm {
            platform: "tiktok".into(),
            format: "wrong-right".into(),
            hook_pattern: "most-people-wrong".into(),
            hook: "Most people use toner wrong".into(),
            first_visual: "Hand rubbing a cotton pad hard across a bare cheek".into(),
            opens_with: "mistake".into(),
            no_voice: false,
            shots: vec![
                shot("Most people soak a cotton pad and rub it hard across the whole face, and it just irritates the skin and wastes the toner.", "Wrong: rubbing"),
                shot("Instead, warm a few drops between clean palms and gently press them into each cheek, then your forehead and chin.", "Right: pressing"),
                shot("Two thin layers beat one wet layer, and your skin feels bouncy, not sticky, in about thirty seconds.", "Two thin layers"),
            ],
            split: Some(SplitShot {
                left_label: "Wrong".into(),
                right_label: "Right".into(),
                left_prompt: "hand rubbing cotton pad on cheek".into(),
                right_prompt: "palms pressing toner into cheek".into(),
            }),
            products: vec!["/products/samplebrand-heartleaf-toner".into()],
            cta: "Save this for tonight.".into(),
            caption_first_line: "Most people use toner wrong, skin care edition".into(),
            caption: "Press, do not rub. Patch test anything new.".into(),
            ask: "Save this for tonight".into(),
            hashtags: vec!["#routinecheck".into(), "#tonerroutine".into(), "#kbeautytips".into()],
            comment_question: "Which step do you skip?".into(),
            save_reason: "steps".into(),
            comment_reply: "It was the SampleBrand Heartleaf toner (affiliate)".into(),
            series_part: 0,
            video_key: String::new(),
        }
    }

    fn instagram() -> ShortForm {
        ShortForm {
            platform: "instagram".into(),
            format: "texture".into(),
            hook_pattern: "two-word-macro".into(),
            hook: "THIS serum.".into(),
            first_visual: "Extreme macro of a glossy serum drop sliding down a glass dropper".into(),
            opens_with: String::new(),
            no_voice: true,
            shots: vec![
                shot("", "THIS serum"),
                shot("", "Skin care glow"),
                shot("", "Save for tonight"),
            ],
            split: None,
            products: vec![],
            cta: "Save this for tonight".into(),
            caption_first_line: "THIS serum: skin care glow in a drop".into(),
            caption: "Slow texture, pretty bottle.".into(),
            ask: "Save this for tonight".into(),
            hashtags: vec!["#routinecheck".into(), "#koreanskincare".into(), "#serumtexture".into()],
            comment_question: "Would you try it?".into(),
            save_reason: "list".into(),
            comment_reply: String::new(),
            series_part: 0,
            video_key: String::new(),
        }
    }

    fn errs_of(mut sf: ShortForm) -> Vec<String> {
        check(&mut sf, &concept()).err().unwrap_or_default()
    }

    #[test]
    fn valid_tiktok_passes() {
        let mut sf = tiktok();
        assert_eq!(check(&mut sf, &concept()), Ok(()));
    }

    #[test]
    fn valid_instagram_passes() {
        let mut sf = instagram();
        assert_eq!(check(&mut sf, &concept()), Ok(()));
    }

    #[test]
    fn long_hook_fails() {
        let mut sf = tiktok();
        sf.hook = "one two three four five six seven eight nine ten eleven".into();
        sf.caption_first_line = "skin care hook".into();
        let e = errs_of(sf);
        assert!(e.iter().any(|m| m.contains("hook has 11 words")), "{e:?}");
    }

    #[test]
    fn generic_tag_fails() {
        let mut sf = tiktok();
        sf.hashtags = vec!["#fyp".into(), "#routinecheck".into(), "#tonerroutine".into()];
        let e = errs_of(sf);
        assert!(e.iter().any(|m| m.contains("#fyp") && m.contains("generic")), "{e:?}");
    }

    #[test]
    fn before_and_after_fails() {
        let mut sf = tiktok();
        sf.caption = "Real before and after in one week. Patch test first.".into();
        let e = errs_of(sf);
        assert!(e.iter().any(|m| m.contains("before and after")), "{e:?}");
    }

    #[test]
    fn retinol_needs_patch_test() {
        let mut sf = tiktok();
        sf.caption = "Add retinol slowly, twice a week.".into();
        let e = errs_of(sf);
        assert!(e.iter().any(|m| m.contains("patch test")), "{e:?}");
        let mut ok = tiktok();
        ok.caption = "Add retinol slowly. Do a patch test first.".into();
        let e = errs_of(ok);
        assert!(!e.iter().any(|m| m.contains("patch test")), "{e:?}");
    }

    #[test]
    fn tiktok_hook_naming_product_fails() {
        let mut sf = tiktok();
        sf.hook = "Most people use heartleaf toner wrong".into();
        let e = errs_of(sf);
        assert!(e.iter().any(|m| m.contains("hook names the product")), "{e:?}");
    }

    #[test]
    fn link_ask_fails() {
        let mut sf = tiktok();
        sf.ask = "Comment GLOW for the link".into();
        let e = errs_of(sf);
        assert!(e.iter().any(|m| m.contains("ask must not")), "{e:?}");
    }

    #[test]
    fn comment_question_needs_mark() {
        let mut sf = tiktok();
        sf.comment_question = "Which step do you skip".into();
        let e = errs_of(sf);
        assert!(e.iter().any(|m| m.contains("comment_question must end with ?")), "{e:?}");
    }

    #[test]
    fn tidy_fixes_tags_and_clears_flatlay_voice() {
        let mut sf = instagram();
        sf.hashtags = vec!["kbeauty".into(), " #KBeauty ".into(), "".into(), "#routinecheck".into()];
        tidy(&mut sf);
        assert_eq!(sf.hashtags, vec!["#kbeauty".to_string(), "#routinecheck".to_string()]);

        let mut fl = tiktok();
        fl.format = "flatlay".into();
        fl.shots.push(shot("", ""));
        let _ = check(&mut fl, &concept());
        if rules::format("tiktok", "flatlay").is_some_and(|f| f.no_voice) {
            assert!(fl.no_voice);
            assert!(fl.shots.iter().all(|s| s.voice.is_empty()));
        }
        assert!(fl.shots.iter().all(|s| !(s.voice.is_empty() && s.on_screen.is_empty())));
    }

    #[test]
    fn checklist_lines() {
        let l = tiktok_checklist(&tiktok());
        assert_eq!(l.len(), 7);
        assert!(l[0].starts_with("[x] First second shows a mistake"));
        assert!(l[4].starts_with("[ ] "));
        let mut bad = tiktok();
        bad.comment_question = "no mark".into();
        assert!(tiktok_checklist(&bad)[2].starts_with("[ ] "));
    }

    #[test]
    fn product_words_skip_generic() {
        assert_eq!(product_words(&concept()), vec!["samplebrand".to_string(), "heartleaf".to_string()]);
    }

    #[test]
    fn whole_word_matching() {
        assert!(has_word("ask a doctor", "doctor"));
        assert!(!has_word("doctoral", "doctor"));
        assert!(has_word("send a dm now", "dm"));
        assert!(!has_word("admin", "dm"));
    }
}
