//! The study rules as data. Keep ids lowercase-with-dashes.
#![allow(dead_code)]

/// One video format for one platform.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Format {
    pub id: &'static str,
    pub platform: &'static str,
    /// Plain-English description for the prompt.
    pub how: &'static str,
    /// Target video length in seconds.
    pub min_s: f32,
    pub max_s: f32,
    /// Music only, no voice-over.
    pub no_voice: bool,
    /// Allowed shot count.
    pub min_shots: usize,
    pub max_shots: usize,
    /// First shot is a split screen.
    pub needs_split: bool,
    /// Real catalog product photos to show (min, max); (0, 0) = none required.
    pub min_products: usize,
    pub max_products: usize,
    /// Max uses in 30 days (0 = no limit).
    pub monthly_max: u32,
}

/// One hook pattern for one platform. `example` is a pattern to learn, never to copy.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pattern {
    pub id: &'static str,
    pub platform: &'static str,
    pub example: &'static str,
    /// "result" | "question" | "mistake"
    pub opens_with: &'static str,
    /// Format ids this pattern suits (first = best).
    pub formats: &'static [&'static str],
    /// Max uses in 30 days (0 = no limit).
    pub monthly_max: u32,
}

/// Spoken words per second used for length maths.
pub const WORDS_PER_SECOND: f32 = 2.5;

static INSTAGRAM_FORMATS: [Format; 7] = [
    Format {
        id: "texture",
        platform: "instagram",
        how: "slow, satisfying extreme close-up of the product texture, or an unboxing with pretty packaging",
        min_s: 7.0,
        max_s: 12.0,
        no_voice: false,
        min_shots: 2,
        max_shots: 3,
        needs_split: false,
        min_products: 0,
        max_products: 1,
        monthly_max: 0,
    },
    Format {
        id: "tip-fix",
        platform: "instagram",
        how: "a practical tip that fixes a common mistake (tips beat product ratings)",
        min_s: 15.0,
        max_s: 25.0,
        no_voice: false,
        min_shots: 3,
        max_shots: 5,
        needs_split: false,
        min_products: 0,
        max_products: 1,
        monthly_max: 0,
    },
    Format {
        id: "split-compare",
        platform: "instagram",
        how: "split-screen comparison: wrong vs right, or fast vs slow",
        min_s: 15.0,
        max_s: 25.0,
        no_voice: false,
        min_shots: 3,
        max_shots: 4,
        needs_split: true,
        min_products: 0,
        max_products: 1,
        monthly_max: 0,
    },
    Format {
        id: "ranking",
        platform: "instagram",
        how: "ranking with the products held in hand, no face needed; a new item every 3-5 seconds",
        min_s: 15.0,
        max_s: 45.0,
        no_voice: false,
        min_shots: 3,
        max_shots: 6,
        needs_split: false,
        min_products: 0,
        max_products: 5,
        monthly_max: 0,
    },
    Format {
        id: "ingredient",
        platform: "instagram",
        how: "a trending ingredient explained simply (PDRN, NAD+, retinal, collagen overnight masks, sample moisturizers and gentle cleansers)",
        min_s: 15.0,
        max_s: 25.0,
        no_voice: false,
        min_shots: 3,
        max_shots: 5,
        needs_split: false,
        min_products: 0,
        max_products: 1,
        monthly_max: 0,
    },
    Format {
        id: "routine",
        platform: "instagram",
        how: "a short routine, one step per shot, a new step every 3-5 seconds",
        min_s: 20.0,
        max_s: 45.0,
        no_voice: false,
        min_shots: 4,
        max_shots: 6,
        needs_split: false,
        min_products: 0,
        max_products: 1,
        monthly_max: 0,
    },
    Format {
        id: "skit",
        platform: "instagram",
        how: "a light comedy skit with someone in a sheet mask",
        min_s: 10.0,
        max_s: 20.0,
        no_voice: false,
        min_shots: 3,
        max_shots: 4,
        needs_split: false,
        min_products: 0,
        max_products: 1,
        monthly_max: 1,
    },
];

static TIKTOK_FORMATS: [Format; 9] = [
    Format {
        id: "flatlay",
        platform: "tiktok",
        how: "5-second faceless flat-lay: 3-4 real products on a plain dark cloth, one short result line, no voice",
        min_s: 5.0,
        max_s: 8.0,
        no_voice: true,
        min_shots: 1,
        max_shots: 1,
        needs_split: false,
        min_products: 3,
        max_products: 4,
        monthly_max: 0,
    },
    Format {
        id: "beginner-routine",
        platform: "tiktok",
        how: "beginner routine, one step per product",
        min_s: 45.0,
        max_s: 90.0,
        no_voice: false,
        min_shots: 4,
        max_shots: 7,
        needs_split: false,
        min_products: 0,
        max_products: 1,
        monthly_max: 0,
    },
    Format {
        id: "wrong-right",
        platform: "tiktok",
        how: "most people do this wrong: the wrong way, then the right way",
        min_s: 20.0,
        max_s: 35.0,
        no_voice: false,
        min_shots: 3,
        max_shots: 5,
        needs_split: true,
        min_products: 0,
        max_products: 1,
        monthly_max: 0,
    },
    Format {
        id: "warning-regret",
        platform: "tiktok",
        how: "a warning or regret ('stop buying these'), ending with what works",
        min_s: 15.0,
        max_s: 25.0,
        no_voice: false,
        min_shots: 3,
        max_shots: 5,
        needs_split: false,
        min_products: 0,
        max_products: 1,
        monthly_max: 0,
    },
    Format {
        id: "series",
        platform: "tiktok",
        how: "numbered series 'Skin care 101, part N', ending with a comment ask for the next part",
        min_s: 45.0,
        max_s: 90.0,
        no_voice: false,
        min_shots: 4,
        max_shots: 7,
        needs_split: false,
        min_products: 0,
        max_products: 1,
        monthly_max: 0,
    },
    Format {
        id: "comment-reply",
        platform: "tiktok",
        how: "a video reply to a viewer question, the question shown on screen",
        min_s: 15.0,
        max_s: 22.0,
        no_voice: false,
        min_shots: 3,
        max_shots: 4,
        needs_split: false,
        min_products: 0,
        max_products: 1,
        monthly_max: 0,
    },
    Format {
        id: "texture",
        platform: "tiktok",
        how: "texture close-up clip with a 3-5 word overlay and a trending sound, no voice",
        min_s: 9.0,
        max_s: 15.0,
        no_voice: true,
        min_shots: 2,
        max_shots: 3,
        needs_split: false,
        min_products: 0,
        max_products: 1,
        monthly_max: 0,
    },
    Format {
        id: "culture",
        platform: "tiktok",
        how: "culture hook: 'them: why do Koreans put rice water on their face?'",
        min_s: 15.0,
        max_s: 22.0,
        no_voice: false,
        min_shots: 3,
        max_shots: 4,
        needs_split: false,
        min_products: 0,
        max_products: 1,
        monthly_max: 0,
    },
    Format {
        id: "face-off",
        platform: "tiktok",
        how: "monthly face-off of two products or ingredients, e.g. rice toner vs snail essence",
        min_s: 15.0,
        max_s: 25.0,
        no_voice: false,
        min_shots: 3,
        max_shots: 5,
        needs_split: true,
        min_products: 0,
        max_products: 2,
        monthly_max: 1,
    },
];

static INSTAGRAM_PATTERNS: [Pattern; 10] = [
    Pattern {
        id: "mistake-fix",
        platform: "instagram",
        example: "You're wasting half of your sheet mask.",
        opens_with: "mistake",
        formats: &["tip-fix", "routine"],
        monthly_max: 0,
    },
    Pattern {
        id: "equation",
        platform: "instagram",
        example: "Rice water + sheet mask = ?",
        opens_with: "question",
        formats: &["ingredient", "tip-fix"],
        monthly_max: 0,
    },
    Pattern {
        id: "split-screen",
        platform: "instagram",
        example: "Fast vs slow: which one is right?",
        opens_with: "mistake",
        formats: &["split-compare"],
        monthly_max: 0,
    },
    Pattern {
        id: "ranking",
        platform: "instagram",
        example: "Top 5 K-beauty bestsellers this month.",
        opens_with: "result",
        formats: &["ranking"],
        monthly_max: 0,
    },
    Pattern {
        id: "ingredient-pov",
        platform: "instagram",
        example: "POV: your skin needs PDRN.",
        opens_with: "question",
        formats: &["ingredient", "texture"],
        monthly_max: 0,
    },
    Pattern {
        id: "future-korea",
        platform: "instagram",
        example: "Korean skincare is already in 2050.",
        opens_with: "result",
        formats: &["ingredient", "texture"],
        monthly_max: 0,
    },
    Pattern {
        id: "verdict",
        platform: "instagram",
        example: "Don't buy this until you see this.",
        opens_with: "result",
        formats: &["texture", "ranking"],
        monthly_max: 0,
    },
    Pattern {
        id: "pain-pov",
        platform: "instagram",
        example: "POV: you hate sticky skincare.",
        opens_with: "mistake",
        formats: &["texture", "tip-fix"],
        monthly_max: 0,
    },
    Pattern {
        id: "two-word-macro",
        platform: "instagram",
        example: "THIS serum.",
        opens_with: "result",
        formats: &["texture"],
        monthly_max: 0,
    },
    Pattern {
        id: "comedy-skit",
        platform: "instagram",
        example: "When the sheet mask has more serum than your skin can drink.",
        opens_with: "question",
        formats: &["skit"],
        monthly_max: 1,
    },
];

static TIKTOK_PATTERNS: [Pattern; 16] = [
    Pattern {
        id: "beginner",
        platform: "tiktok",
        example: "If I were new to skin care, this is all I'd use",
        opens_with: "result",
        formats: &["beginner-routine"],
        monthly_max: 0,
    },
    Pattern {
        id: "beginner-flatlay",
        platform: "tiktok",
        example: "The only 4 things you need for skin care",
        opens_with: "result",
        formats: &["flatlay"],
        monthly_max: 0,
    },
    Pattern {
        id: "most-people-wrong",
        platform: "tiktok",
        example: "Most people use toner wrong",
        opens_with: "mistake",
        formats: &["wrong-right"],
        monthly_max: 0,
    },
    Pattern {
        id: "stop-buying",
        platform: "tiktok",
        example: "Stop buying these if you want skin care",
        opens_with: "mistake",
        formats: &["warning-regret"],
        monthly_max: 0,
    },
    Pattern {
        id: "regret",
        platform: "tiktok",
        example: "Side eye the money wasted before skin care",
        opens_with: "mistake",
        formats: &["warning-regret"],
        monthly_max: 0,
    },
    Pattern {
        id: "outdated",
        platform: "tiktok",
        example: "Skin care tips that are outdated now",
        opens_with: "mistake",
        formats: &["warning-regret", "wrong-right"],
        monthly_max: 0,
    },
    Pattern {
        id: "them-vs-us",
        platform: "tiktok",
        example: "them: 'why do Koreans love rice water so much?'",
        opens_with: "question",
        formats: &["culture"],
        monthly_max: 0,
    },
    Pattern {
        id: "no-gatekeeping",
        platform: "tiktok",
        example: "No gatekeeping: the routine behind this glow",
        opens_with: "result",
        formats: &["beginner-routine", "series"],
        monthly_max: 0,
    },
    Pattern {
        id: "skin-question",
        platform: "tiktok",
        example: "Why does skin look like this after one week?",
        opens_with: "question",
        formats: &["comment-reply", "series"],
        monthly_max: 0,
    },
    Pattern {
        id: "comment-reply",
        platform: "tiktok",
        example: "Replying to: does this work on dry skin?",
        opens_with: "question",
        formats: &["comment-reply"],
        monthly_max: 0,
    },
    Pattern {
        id: "versus",
        platform: "tiktok",
        example: "Rice toner vs snail essence: which one is for you?",
        opens_with: "question",
        formats: &["face-off"],
        monthly_max: 1,
    },
    Pattern {
        id: "series",
        platform: "tiktok",
        example: "Skin care 101, part 1",
        opens_with: "question",
        formats: &["series"],
        monthly_max: 0,
    },
    Pattern {
        id: "finished-it",
        platform: "tiktok",
        example: "The whole jar, honestly reviewed",
        opens_with: "result",
        formats: &["texture", "warning-regret"],
        monthly_max: 0,
    },
    Pattern {
        id: "not-sponsored",
        platform: "tiktok",
        example: "Not sponsored: the one reviewers keep rebuying",
        opens_with: "result",
        formats: &["texture", "flatlay"],
        monthly_max: 0,
    },
    Pattern {
        id: "body",
        platform: "tiktok",
        example: "Your skin care shouldn't stop at your face",
        opens_with: "result",
        formats: &["texture", "beginner-routine"],
        monthly_max: 0,
    },
    Pattern {
        id: "next-part",
        platform: "tiktok",
        example: "Comment your skin worry, part 2 answers it",
        opens_with: "question",
        formats: &["series"],
        monthly_max: 0,
    },
];

pub fn formats(platform: &str) -> &'static [Format] {
    match platform {
        "instagram" => &INSTAGRAM_FORMATS,
        "tiktok" => &TIKTOK_FORMATS,
        _ => &[],
    }
}

pub fn patterns(platform: &str) -> &'static [Pattern] {
    match platform {
        "instagram" => &INSTAGRAM_PATTERNS,
        "tiktok" => &TIKTOK_PATTERNS,
        _ => &[],
    }
}

pub fn format(platform: &str, id: &str) -> Option<&'static Format> {
    formats(platform).iter().find(|f| f.id == id)
}

pub fn pattern(platform: &str, id: &str) -> Option<&'static Pattern> {
    patterns(platform).iter().find(|p| p.id == id)
}

/// Spoken words allowed for the whole voice-over (hook + shots + cta) of a format:
/// (min, max). (0, 0) for no-voice formats.
pub fn voice_words(f: &Format) -> (usize, usize) {
    if f.no_voice {
        return (0, 0);
    }
    (
        ((f.min_s - 1.0) * 2.2).floor().max(0.0) as usize,
        ((f.max_s - 0.6) * 2.6).ceil().max(0.0) as usize,
    )
}

/// Strong actives that need a patch-test line in the caption.
pub const STRONG_ACTIVES: &[&str] = &[
    "retinal", "retinol", "retinoid", "tretinoin", "aha", "bha", "pha", "glycolic", "salicylic", "lactic acid", "mandelic", "vitamin c", "ascorbic", "benzoyl", "azelaic", "exfoliating acid", "peel",
];
/// Caption first line must contain one of these (or the product/ingredient name).
pub const SEARCH_WORDS: &[&str] = &["skin care", "korean skincare", "korean skin care", "k-beauty", "kbeauty"];
/// Generic hashtags that are not "specific" (rejected).
pub const GENERIC_TAGS: &[&str] = &[
    "#fyp", "#foryou", "#foryoupage", "#viral", "#trending", "#explore", "#explorepage", "#reels", "#reelsinstagram", "#instagood", "#tiktok", "#love", "#follow", "#like4like",
];
/// Phrases that make invented results, reviews, expert titles or medical claims (rejected).
pub const DISHONEST_PHRASES: &[&str] = &[
    "before and after", "before/after", "results in", "i tried",
    "i've been using", "i have been using", "i use this", "i finished",
    "i rebuy", "i bought", "we tested", "tested by us",
    "dermatologist", "derm approved", "doctor", "esthetician",
    "clinically", "proven", "guaranteed", "cure",
    "cures", "heals", "treats acne", "eczema",
    "rosacea", "5 stars from",
];

/// The platform's rules as a short text block for the LLM prompt.
pub fn platform_rules_text(platform: &str) -> String {
    match platform {
        "instagram" => INSTAGRAM_RULES_TEXT.to_string(),
        "tiktok" => TIKTOK_RULES_TEXT.to_string(),
        _ => String::new(),
    }
}

const INSTAGRAM_RULES_TEXT: &str = r#"Instagram Reels rules:
- Goal: every Reel earns shares and saves, not only views.
- Length: texture and unboxing Reels 7-12 s; tips and comparisons 15-25 s; rankings and routines up to 45 s, with a new item every 3-5 s.
- First second: one striking visual (extreme macro of a glossy texture, product dots on skin, product in ice, split face) plus 2-8 words of on-screen text in the first frame, readable with sound off.
- Use exactly one hook pattern per Reel. Patterns are examples to learn from, never to copy word for word.
- Keep text on screen so the Reel works muted; a trending sound is added by hand.
- Caption: the first line repeats the hook with search words (skin care, Korean skincare, the product or ingredient). One clear ask, such as "Save this for tonight" or "Send this to a friend". 3-5 specific hashtags, no generic ones.
- Honesty: never invent results, before/after photos, reviews or expert titles. Say "ad" or "affiliate" when paid. No medical claims.
- Suggest a patch test for strong actives such as retinal, acids or vitamin C.
- Tips that fix a common mistake beat product ratings; rankings show products held in hand."#;

const TIKTOK_RULES_TEXT: &str = r#"TikTok rules:
- What wins: saves and shares over views. Good organic videos get 4-10% likes and 1-4% saves.
- Real skin and real products, never stock footage. Texture close-ups work. Body care counts as skin care.
- Lengths: 5-8 s for flat-lays; 15-22 s for visual clips; 45-90 s for routines and series parts.
- Checks before posting: does the first second show a result, a question or a mistake? Is there a reason to save it (steps, a list, a warning)? Does it leave one small question for comments?
- Name the product in a comment reply, not in the first second.
- Use one hook pattern per video. Patterns are examples to learn from, never to copy word for word.
- Caption: first line has search words (skin care, Korean skincare, the product or ingredient). One small question for comments. 3-5 specific hashtags, no generic ones like #fyp.
- Honesty: never claim to have used, finished or rebought a product; write it as research or what reviewers say. Never invent results, reviews, quotes or expert titles. Say "ad" or "affiliate" when paid. No medical claims.
- Suggest a patch test for strong actives. If 1%+ of viewers save a video, make a follow-up."#;

#[cfg(test)]
mod tests {
    use super::*;

    const PLATFORMS: [&str; 2] = ["instagram", "tiktok"];

    #[test]
    fn counts() {
        assert_eq!(patterns("instagram").len(), 10);
        assert_eq!(formats("instagram").len(), 7);
        assert_eq!(patterns("tiktok").len(), 16);
        assert_eq!(formats("tiktok").len(), 9);
        assert!(formats("youtube").is_empty());
        assert!(patterns("youtube").is_empty());
        assert!(platform_rules_text("youtube").is_empty());
        assert!(!platform_rules_text("instagram").is_empty());
        assert!(!platform_rules_text("tiktok").is_empty());
    }

    #[test]
    fn pattern_formats_exist() {
        for p in PLATFORMS {
            for pat in patterns(p) {
                assert_eq!(pat.platform, p);
                assert!(!pat.formats.is_empty(), "{} has no formats", pat.id);
                for f in pat.formats {
                    assert!(format(p, f).is_some(), "{p}: pattern {} names missing format {f}", pat.id);
                }
            }
        }
    }

    #[test]
    fn ids_unique() {
        for p in PLATFORMS {
            let mut f: Vec<_> = formats(p).iter().map(|x| x.id).collect();
            f.sort();
            f.dedup();
            assert_eq!(f.len(), formats(p).len(), "{p}: duplicate format id");
            let mut q: Vec<_> = patterns(p).iter().map(|x| x.id).collect();
            q.sort();
            q.dedup();
            assert_eq!(q.len(), patterns(p).len(), "{p}: duplicate pattern id");
        }
    }

    #[test]
    fn lengths_and_shapes_sane() {
        for p in PLATFORMS {
            for f in formats(p) {
                assert_eq!(f.platform, p);
                assert!(f.min_s < f.max_s, "{p}/{}: min_s >= max_s", f.id);
                assert!(f.min_shots >= 1 && f.min_shots <= f.max_shots, "{p}/{}", f.id);
                assert!(f.min_products <= f.max_products, "{p}/{}", f.id);
            }
            for pat in patterns(p) {
                assert!(
                    ["result", "question", "mistake"].contains(&pat.opens_with),
                    "{p}/{}: bad opens_with",
                    pat.id
                );
            }
        }
    }

    #[test]
    fn voice_word_ranges() {
        let flat = format("tiktok", "flatlay").unwrap();
        assert_eq!(voice_words(flat), (0, 0));
        let routine = format("tiktok", "beginner-routine").unwrap();
        let (lo, hi) = voice_words(routine);
        assert!(lo < hi, "{lo} {hi}");
        for p in PLATFORMS {
            for f in formats(p).iter().filter(|f| !f.no_voice) {
                let (lo, hi) = voice_words(f);
                assert!(lo > 0 && lo < hi, "{p}/{}: {lo} {hi}", f.id);
            }
        }
    }
}
