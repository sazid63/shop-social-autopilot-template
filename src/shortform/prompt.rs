//! LLM prompt for one short-form version + parsing the reply.
#![allow(dead_code)]
use super::rules::{self, Format, Pattern};
use crate::hooks::BankHook;
use crate::models::{Shot, ShortForm, SplitShot, VideoConcept};

/// The prompt that turns a concept into one Instagram Reel or TikTok script.
/// `pages`: real catalog page paths (e.g. "/products/x") the reply may use in `products`.
pub fn build_prompt(c: &VideoConcept, platform: &str, f: &Format, p: &Pattern, series_part: u32, bank: &[BankHook], lessons: &str, pages: &[String]) -> String {
    let tiktok = platform == "tiktok";
    let name = if tiktok { "TikTok" } else { "Instagram Reel" };
    let mut s = String::new();

    s.push_str(&format!("You write the {name} version of a Beauty Shop video. Beauty Shop is a Korean skincare affiliate shop.\n\n"));

    // Source video
    let voices: Vec<&str> = c.shots.iter().map(|x| x.voice.trim()).filter(|v| !v.is_empty()).collect();
    let keywords: Vec<&str> = c.keywords.iter().take(8).map(|k| k.as_str()).collect();
    s.push_str("SOURCE VIDEO (the shared video that other platforms use; you write a new, different script for this platform):\n");
    s.push_str(&format!("- Title: {}\n", c.title));
    s.push_str(&format!("- Description: {}\n", c.description));
    s.push_str(&format!("- Product page: {}\n", c.target_path));
    s.push_str(&format!("- Its hook: {}\n", c.hook));
    s.push_str(&format!("- What its shots say: {}\n", voices.join(" / ")));
    s.push_str(&format!("- Keywords: {}\n\n", keywords.join(", ")));

    // Platform rules
    let rules_text = rules::platform_rules_text(platform);
    if !rules_text.trim().is_empty() {
        s.push_str(&format!("{name} RULES:\n{}\n\n", rules_text.trim()));
    }

    // Format
    s.push_str(&format!("FORMAT: {} - {}\n", f.id, f.how));
    s.push_str(&format!("- Length: {}-{} seconds in total.\n", f.min_s, f.max_s));
    s.push_str(&format!("- Shots: {}-{} shots.\n", f.min_shots, f.max_shots));
    if f.no_voice {
        s.push_str("- No voice-over: every shot's voice is empty (\"\"); text on screen carries it. Set \"no_voice\": true.\n");
    } else {
        let (lo, hi) = rules::voice_words(f);
        s.push_str(&format!(
            "- Voice-over: {lo}-{hi} spoken words in total (the hook, every shot's voice and the cta together; about 2.5 words per second). Set \"no_voice\": false.\n"
        ));
    }
    s.push('\n');

    // Hook pattern
    s.push_str(&format!(
        "HOOK PATTERN: {}. Example: \"{}\" - this is a pattern to learn, never copy the words. Write your own hook for this product. The first second must show a {}.\n",
        p.id, p.example, p.opens_with
    ));
    s.push_str(if tiktok {
        "- The hook is 2-8 words of text on screen from the very first frame, readable with the sound off (for a texture clip use 3-5 words).\n"
    } else {
        "- The hook is 2-8 words of text on screen from the very first frame, readable with the sound off.\n"
    });
    if tiktok {
        s.push_str("- TikTok: never name the product or the brand in the hook or in the first shot. Name it in comment_reply instead.\n");
    }
    s.push_str(
        "- first_visual: ONE striking first-second picture (an extreme macro of a glossy texture, product dots on skin, the product in ice, a split face, or the flat-lay). \
         shots[0].image_prompt must describe that same picture as a vertical photo with real skin texture, no text and no logos.\n",
    );
    if series_part > 0 {
        s.push_str(&format!(
            "- This is a series: \"Skin care 101, part {series_part}\". The hook must include \"part {series_part}\" and the cta must ask viewers to comment for the next part.\n"
        ));
    }
    s.push('\n');

    // Split + products
    if f.needs_split {
        s.push_str("SPLIT SCREEN: the first shot is a split screen. Fill \"split\" with left_label and right_label (1-2 words each, for example WRONG/RIGHT or FAST/SLOW), left_prompt and right_prompt (photo descriptions: vertical photo, real skin texture, no text, no logos).\n");
    } else {
        s.push_str("SPLIT SCREEN: not used. Set \"split\" to null.\n");
    }
    if f.max_products > 0 {
        let list: Vec<&str> = pages.iter().take(40).map(|x| x.as_str()).collect();
        s.push_str(&format!(
            "PRODUCTS: pick {}-{} site paths for \"products\" ONLY from this list (real shop pages, shown as product photos): {}\n",
            f.min_products,
            f.max_products,
            list.join(", ")
        ));
    } else {
        s.push_str("PRODUCTS: not used. Set \"products\" to [].\n");
    }
    s.push('\n');

    // Caption
    s.push_str("CAPTION:\n");
    s.push_str("- caption_first_line repeats the hook with search words (skin care, Korean skincare, the product or the ingredient).\n");
    s.push_str("- caption: 2-4 short sentences, under 600 characters, no links.\n");
    s.push_str("- ask: exactly ONE ask, for example \"Save this for tonight\", \"Send this to a friend\", or the comment question. Never \"comment X for the link\" and never ask for DMs.\n");
    s.push_str("- hashtags: 3-5 specific tags with #. Never #fyp #viral #foryou #explore #reels #trending.\n");
    s.push_str("- comment_question: one small question that ends with \"?\".\n");
    s.push_str("- save_reason: \"steps\" or \"list\" or \"warning\" (why someone would save it).\n");
    s.push_str(&format!("- opens_with: \"{}\".\n", p.opens_with));
    if tiktok {
        s.push_str("- comment_reply: one friendly line that names the product.\n");
    } else {
        s.push_str("- comment_reply: \"\" (empty).\n");
    }
    s.push('\n');

    // Honesty
    s.push_str("HONESTY (must follow):\n");
    s.push_str("- Never invent results, before/after photos, reviews, ratings or expert titles.\n");
    s.push_str("- Never claim we used, tried, finished or bought anything. Hooks like \"finished-it\", \"not-sponsored\" or \"regret\" speak about what reviewers say or what the product is, not about our own use.\n");
    s.push_str("- No medical claims: no cure, treat, heal, acne treatment, eczema or rosacea.\n");
    s.push_str("- If a strong active appears (retinal, retinol, AHA, BHA, vitamin C, acids, peels), the caption must include \"Patch test first.\"\n");
    s.push_str("- The post is affiliate content; the app adds the disclosure, so do not write one yourself.\n\n");

    // Hook bank + lessons
    if !bank.is_empty() {
        s.push_str(&crate::hooks::platform_bank_prompt_block(bank));
        s.push('\n');
    }
    if !lessons.trim().is_empty() {
        s.push_str(&format!("What worked before:\n{}\n\n", lessons.trim()));
    }

    // JSON shape
    s.push_str("Reply with ONE JSON object and nothing else (no text around it, no markdown). Exact shape:\n");
    s.push_str(
        "{\"hook\": \"2-8 words\", \"first_visual\": \"the first-second picture\", \"opens_with\": \"result|question|mistake\", \"no_voice\": false, \
         \"shots\": [{\"voice\": \"spoken line\", \"on_screen\": \"1-8 words\", \"footage_query\": \"2-4 words\", \"image_prompt\": \"vertical photo description\"}], \
         \"split\": null, \"products\": [], \"cta\": \"last line\", \"caption_first_line\": \"\", \"caption\": \"\", \"ask\": \"\", \
         \"hashtags\": [\"#tag\"], \"comment_question\": \"?\", \"save_reason\": \"steps|list|warning\", \"comment_reply\": \"\"}\n",
    );
    s.push_str("Each shot's on_screen is 1-8 words and footage_query is 2-4 words.\n");
    s
}

fn str_of(v: &serde_json::Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").trim().to_string()
}

fn strings_of(v: &serde_json::Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|i| i.as_str()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect())
        .unwrap_or_default()
}

/// Parse the LLM reply (JSON object, maybe wrapped in text/```json) into a ShortForm.
/// Sets platform, format and hook_pattern from the arguments (the reply cannot change them).
pub fn parse(text: &str, platform: &str, f: &Format, p: &Pattern, series_part: u32) -> Result<ShortForm, String> {
    let start = text.find('{').ok_or("no JSON object in the reply")?;
    let end = text.rfind('}').ok_or("no JSON object in the reply")?;
    if end <= start {
        return Err("no JSON object in the reply".into());
    }
    let v: serde_json::Value = serde_json::from_str(&text[start..=end]).map_err(|e| format!("bad JSON in the reply: {e}"))?;
    if !v.is_object() {
        return Err("the reply is not a JSON object".into());
    }

    let shots: Vec<Shot> = v
        .get("shots")
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter(|s| s.is_object())
                .map(|s| Shot { voice: str_of(s, "voice"), on_screen: str_of(s, "on_screen"), footage_query: str_of(s, "footage_query"), image_prompt: str_of(s, "image_prompt") })
                .collect()
        })
        .unwrap_or_default();
    if shots.is_empty() {
        return Err("the reply has no shots".into());
    }

    let split = v.get("split").filter(|s| s.is_object()).map(|s| SplitShot {
        left_label: str_of(s, "left_label"),
        right_label: str_of(s, "right_label"),
        left_prompt: str_of(s, "left_prompt"),
        right_prompt: str_of(s, "right_prompt"),
    });

    Ok(ShortForm {
        platform: platform.to_string(),
        format: f.id.to_string(),
        hook_pattern: p.id.to_string(),
        hook: str_of(&v, "hook"),
        first_visual: str_of(&v, "first_visual"),
        opens_with: str_of(&v, "opens_with"),
        no_voice: v.get("no_voice").and_then(|x| x.as_bool()).unwrap_or(f.no_voice),
        shots,
        split,
        products: strings_of(&v, "products"),
        cta: str_of(&v, "cta"),
        caption_first_line: str_of(&v, "caption_first_line"),
        caption: str_of(&v, "caption"),
        ask: str_of(&v, "ask"),
        hashtags: strings_of(&v, "hashtags"),
        comment_question: str_of(&v, "comment_question"),
        save_reason: str_of(&v, "save_reason"),
        comment_reply: str_of(&v, "comment_reply"),
        series_part,
        video_key: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt() -> Format {
        Format {
            id: "test-format",
            platform: "tiktok",
            how: "a test format",
            min_s: 15.0,
            max_s: 22.0,
            no_voice: false,
            min_shots: 3,
            max_shots: 5,
            needs_split: true,
            min_products: 2,
            max_products: 4,
            monthly_max: 0,
        }
    }

    fn pat() -> Pattern {
        Pattern { id: "test-pattern", platform: "tiktok", example: "Most people use toner wrong", opens_with: "mistake", formats: &["test-format"], monthly_max: 0 }
    }

    fn concept() -> VideoConcept {
        let mut c = VideoConcept::new("beauty");
        c.title = "Rice toner basics".into();
        c.target_path = "/products/rice-toner".into();
        c.keywords = vec!["rice toner".into()];
        c
    }

    #[test]
    fn prompt_has_the_key_parts() {
        let pages = vec!["/products/rice-toner".to_string(), "/products/snail-essence".to_string()];
        let s = build_prompt(&concept(), "tiktok", &fmt(), &pat(), 3, &[], "", &pages);
        assert!(s.contains("test-format"));
        assert!(s.contains("15-22 seconds"));
        assert!(s.contains("never copy"));
        assert!(s.contains("Patch test first"));
        assert!(s.contains("/products/snail-essence"));
        assert!(s.contains("part 3"));
        assert!(s.contains("TikTok"));
        let s0 = build_prompt(&concept(), "instagram", &fmt(), &pat(), 0, &[], "", &pages);
        assert!(!s0.contains("part 0"));
        assert!(s0.contains("Instagram Reel"));
    }

    #[test]
    fn parse_fenced_reply_fills_everything() {
        let reply = "Here you go:\n```json\n{\"hook\":\"Toner wrong?\",\"first_visual\":\"macro\",\"opens_with\":\"mistake\",\"no_voice\":true,\
\"shots\":[{\"voice\":\"\",\"on_screen\":\"Wrong\",\"footage_query\":\"toner pour\",\"image_prompt\":\"photo\"}],\
\"split\":{\"left_label\":\"WRONG\",\"right_label\":\"RIGHT\",\"left_prompt\":\"l\",\"right_prompt\":\"r\"},\
\"products\":[\"/products/a\"],\"cta\":\"Part 2?\",\"caption_first_line\":\"Skin care toner\",\"caption\":\"Body\",\"ask\":\"Save this for tonight\",\
\"hashtags\":[\"#routinecheck\"],\"comment_question\":\"Which one?\",\"save_reason\":\"steps\",\"comment_reply\":\"It is X\"}\n```";
        let sf = parse(reply, "instagram", &fmt(), &pat(), 2).unwrap();
        assert_eq!(sf.platform, "instagram");
        assert_eq!(sf.format, "test-format");
        assert_eq!(sf.hook_pattern, "test-pattern");
        assert_eq!(sf.series_part, 2);
        assert_eq!(sf.hook, "Toner wrong?");
        assert_eq!(sf.first_visual, "macro");
        assert_eq!(sf.opens_with, "mistake");
        assert!(sf.no_voice);
        assert_eq!(sf.shots.len(), 1);
        assert_eq!(sf.shots[0].footage_query, "toner pour");
        assert_eq!(sf.split.as_ref().unwrap().right_label, "RIGHT");
        assert_eq!(sf.products, vec!["/products/a".to_string()]);
        assert_eq!(sf.cta, "Part 2?");
        assert_eq!(sf.caption_first_line, "Skin care toner");
        assert_eq!(sf.ask, "Save this for tonight");
        assert_eq!(sf.hashtags, vec!["#routinecheck".to_string()]);
        assert_eq!(sf.comment_question, "Which one?");
        assert_eq!(sf.save_reason, "steps");
        assert_eq!(sf.comment_reply, "It is X");
        assert!(sf.video_key.is_empty());
    }

    #[test]
    fn parse_is_tolerant_and_strict_about_json() {
        let sf = parse("{\"hook\":\"h\",\"split\":null,\"shots\":[{\"on_screen\":\"a\"}]}", "tiktok", &fmt(), &pat(), 0).unwrap();
        assert!(sf.split.is_none());
        assert!(sf.products.is_empty());
        assert!(!sf.no_voice); // falls back to the format's value
        assert_eq!(sf.shots[0].voice, "");
        assert!(parse("sorry, I cannot do that", "tiktok", &fmt(), &pat(), 0).is_err());
        assert!(parse("{\"hook\":\"h\",\"shots\":[]}", "tiktok", &fmt(), &pat(), 0).is_err());
    }
}
