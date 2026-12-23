// ============================================================================
// Research - daily video ideas for both shops.
// Providers are tried in this order and any provider without a key is skipped:
//   Gemini -> Groq -> OpenRouter (free models) -> Perplexity -> DeepSeek -> Cohere
// Several keys per provider are rotated (NAME_API_KEY, NAME_API_KEY_1, ...).
// No local models. No Python. No Node.js.
// ============================================================================

use crate::models::{ALL_SHOPS, ShopConfig, VideoConcept};
use crate::PipelineState;
use reqwest::Client;

/// Collect all registered keys for a provider: env vars first, then keys.json.
pub fn collect_provider_keys(prefix: &str) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();

    // Indexed env vars: PREFIX_API_KEY (i=0), PREFIX_API_KEY_1, _2, ...
    for i in 0..20u32 {
        let var_name = if i == 0 {
            format!("{}_API_KEY", prefix)
        } else {
            format!("{}_API_KEY_{}", prefix, i)
        };
        if let Ok(key) = std::env::var(&var_name) {
            if !key.is_empty() && !keys.contains(&key) {
                keys.push(key);
            }
        }
    }

    // Cloudflare's token is called CLOUDFLARE_API_TOKEN (it also needs CLOUDFLARE_ACCOUNT_ID).
    if prefix == "CLOUDFLARE" {
        let has_account = std::env::var("CLOUDFLARE_ACCOUNT_ID").map(|v| !v.trim().is_empty()).unwrap_or(false);
        if !has_account {
            return Vec::new();
        }
        if let Ok(key) = std::env::var("CLOUDFLARE_API_TOKEN") {
            if !key.is_empty() && !keys.contains(&key) {
                keys.push(key);
            }
        }
    }

    // Keys registered at runtime via Telegram /addkey
    for key in crate::key_rotation::load_keys(prefix) {
        if !key.is_empty() && !keys.contains(&key) {
            keys.push(key);
        }
    }

    keys
}

fn rotation_state_path() -> Option<std::path::PathBuf> {
    crate::models::project_root()
        .ok()
        .map(|r| r.join("data").join("rotation_state.json"))
}

fn load_rotation_cursor(prefix: &str) -> u32 {
    let path = match rotation_state_path() {
        Some(p) => p,
        None => return 0,
    };
    if !path.exists() {
        return 0;
    }
    let content = std::fs::read_to_string(&path).unwrap_or_default();
    let parsed: std::collections::HashMap<String, u32> =
        serde_json::from_str(&content).unwrap_or_default();
    *parsed.get(prefix).unwrap_or(&0)
}

fn save_rotation_cursor(prefix: &str, value: u32) {
    let path = match rotation_state_path() {
        Some(p) => p,
        None => return,
    };
    let mut parsed: std::collections::HashMap<String, u32> = if path.exists() {
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|c| serde_json::from_str(&c).ok())
            .unwrap_or_default()
    } else {
        std::collections::HashMap::new()
    };
    parsed.insert(prefix.to_string(), value);
    if let Ok(json) = serde_json::to_string_pretty(&parsed) {
        let _ = std::fs::write(&path, json);
    }
}

// -----------------------------------------------------------------------------
// Providers
// -----------------------------------------------------------------------------

/// Gemini models to try, best first. The "-latest" aliases keep working when
/// Google retires a specific version (gemini-1.5-flash was retired and broke the old code).
const GEMINI_MODELS: [&str; 2] = ["gemini-flash-lite-latest", "gemini-flash-latest"];

/// Order in which providers are tried. A provider without a key is skipped.
/// Groq first (about 1,000 free requests a day), then Cloudflare Workers AI, then Gemini
/// (its free limit was cut hard), then the rest.
pub const PROVIDER_ORDER: [&str; 7] = ["GROQ", "CLOUDFLARE", "GEMINI", "OPENROUTER", "PERPLEXITY", "DEEPSEEK", "COHERE"];

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| default.to_string())
}

/// All keys of one provider, starting from a rotating position so every
/// account gets used (and a rate-limited account is simply skipped).
fn rotated_keys(prefix: &str) -> Vec<String> {
    let mut keys = collect_provider_keys(prefix);
    if keys.len() > 1 {
        let cursor = load_rotation_cursor(prefix) as usize % keys.len();
        keys.rotate_left(cursor);
        save_rotation_cursor(prefix, (cursor as u32) + 1);
    }
    keys
}

/// Pull the text out of an OpenAI-style answer (choices[0].message.content).
fn openai_text(v: &serde_json::Value) -> Option<String> {
    let t = v["choices"][0]["message"]["content"].as_str()?.trim().to_string();
    if t.is_empty() { None } else { Some(t) }
}

/// Pull the text out of a Cohere v2 answer (message.content[].text).
fn cohere_text(v: &serde_json::Value) -> Option<String> {
    let t: String = v["message"]["content"]
        .as_array()?
        .iter()
        .filter_map(|p| p["text"].as_str())
        .collect::<Vec<_>>()
        .join("");
    if t.trim().is_empty() { None } else { Some(t) }
}

/// One OpenAI-compatible chat call (Groq, OpenRouter, Perplexity, DeepSeek).
async fn openai_chat(
    client: &Client,
    endpoint: &str,
    key: &str,
    model: &str,
    prompt: &str,
    extra_headers: &[(&str, &str)],
) -> Result<String, String> {
    let body = serde_json::json!({
        "model": model,
        "messages": [{ "role": "user", "content": prompt }],
        "temperature": 0.8,
        "max_tokens": 6000
    });
    let mut req = client.post(endpoint).bearer_auth(key).json(&body);
    for (k, v) in extra_headers {
        req = req.header(*k, *v);
    }
    let resp = req.send().await.map_err(|e| format!("{}: request failed ({})", model, e.without_url()))?;
    let status = resp.status();
    let value: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    if !status.is_success() {
        let msg = value["error"]["message"].as_str().or(value["message"].as_str()).unwrap_or("unknown error");
        return Err(format!("{}: HTTP {} {}", model, status.as_u16(), msg));
    }
    openai_text(&value).ok_or_else(|| format!("{}: empty answer", model))
}

/// Free OpenRouter models that exist today (the list changes often), biggest context first.
async fn openrouter_free_models(client: &Client, key: &str) -> Vec<String> {
    if let Ok(m) = std::env::var("OPENROUTER_MODEL") {
        if !m.trim().is_empty() {
            return vec![m.trim().to_string()];
        }
    }
    let resp = match client.get("https://openrouter.ai/api/v1/models").bearer_auth(key).send().await {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    let v: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    pick_free_models(&v, 4)
}

/// Pure helper (tested): free text models, largest context first.
pub fn pick_free_models(list: &serde_json::Value, max: usize) -> Vec<String> {
    let mut found: Vec<(u64, String)> = list["data"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|m| {
                    let p = &m["pricing"];
                    p["prompt"].as_str() == Some("0") && p["completion"].as_str() == Some("0")
                })
                .filter(|m| {
                    // text in, text out only
                    let out = m["architecture"]["output_modalities"].as_array();
                    out.map(|o| o.iter().all(|x| x.as_str() == Some("text"))).unwrap_or(true)
                })
                .filter_map(|m| {
                    let id = m["id"].as_str()?.to_string();
                    let low = id.to_lowercase();
                    if ["guard", "embed", "image", "audio", "lyria"].iter().any(|bad| low.contains(bad)) {
                        return None;
                    }
                    Some((m["context_length"].as_u64().unwrap_or(0), id))
                })
                .collect()
        })
        .unwrap_or_default();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().take(max).map(|(_, id)| id).collect()
}

async fn cohere_chat(client: &Client, key: &str, prompt: &str) -> Result<String, String> {
    let model = env_or("COHERE_MODEL", "command-a-03-2025");
    let body = serde_json::json!({
        "model": model,
        "messages": [{ "role": "user", "content": prompt }],
        "temperature": 0.8
    });
    let url = env_or("COHERE_ENDPOINT", "https://api.cohere.com/v2/chat");
    let resp = client
        .post(&url)
        .bearer_auth(key)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("cohere request failed ({})", e.without_url()))?;
    let status = resp.status();
    let value: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    if !status.is_success() {
        let msg = value["message"].as_str().unwrap_or("unknown error");
        return Err(format!("cohere: HTTP {} {}", status.as_u16(), msg));
    }
    cohere_text(&value).ok_or_else(|| "cohere: empty answer".to_string())
}

/// Ask one provider (all of its keys) and return the raw text of the answer.
async fn ask_provider(client: &Client, provider: &str, prompt: &str) -> Result<String, String> {
    if provider == "GEMINI" {
        return gemini_generate_text(client, prompt, true).await;
    }
    let keys = rotated_keys(provider);
    if keys.is_empty() {
        return Err(format!("{}_API_KEY not set", provider));
    }
    let mut last = String::from("no attempt made");
    for key in &keys {
        let r = match provider {
            "GROQ" => {
                let model = env_or("GROQ_MODEL", "openai/gpt-oss-120b");
                let url = env_or("GROQ_ENDPOINT", "https://api.groq.com/openai/v1/chat/completions");
                openai_chat(client, &url, key, &model, prompt, &[]).await
            }
            "PERPLEXITY" => {
                let model = env_or("PERPLEXITY_MODEL", "sonar");
                let url = env_or("PERPLEXITY_ENDPOINT", "https://api.perplexity.ai/chat/completions");
                openai_chat(client, &url, key, &model, prompt, &[]).await
            }
            "DEEPSEEK" => {
                let model = env_or("DEEPSEEK_MODEL", "deepseek-chat");
                let url = env_or("DEEPSEEK_ENDPOINT", "https://api.deepseek.com/v1/chat/completions");
                openai_chat(client, &url, key, &model, prompt, &[]).await
            }
            "OPENROUTER" => {
                let url = env_or("OPENROUTER_ENDPOINT", "https://openrouter.ai/api/v1/chat/completions");
                let models = openrouter_free_models(client, key).await;
                if models.is_empty() {
                    Err("no free OpenRouter model found".to_string())
                } else {
                    let mut out = Err(String::new());
                    for m in &models {
                        out = openai_chat(client, &url, key, m, prompt, &[("X-Title", "Social Media Automation")]).await;
                        if out.is_ok() {
                            break;
                        }
                    }
                    out
                }
            }
            "COHERE" => cohere_chat(client, key, prompt).await,
            "CLOUDFLARE" => {
                let account = std::env::var("CLOUDFLARE_ACCOUNT_ID").unwrap_or_default();
                let model = env_or("CLOUDFLARE_MODEL", "@cf/meta/llama-3.3-70b-instruct-fp8-fast");
                let url = format!("https://api.cloudflare.com/client/v4/accounts/{}/ai/v1/chat/completions", account.trim());
                openai_chat(client, &url, key, &model, prompt, &[]).await
            }
            other => Err(format!("unknown provider {}", other)),
        };
        match r {
            Ok(t) => return Ok(t),
            Err(e) => last = e,
        }
    }
    Err(last)
}

// -----------------------------------------------------------------------------
// Research Module State
// -----------------------------------------------------------------------------

pub struct ResearchState {
    pub client: Client,
    pub last_research: Option<String>,
    pub concepts_generated_today: u32,
}

impl ResearchState {
    pub fn new() -> Self {
        Self {
            client: Client::new(),
            last_research: None,
            concepts_generated_today: 0,
        }
    }
}

// -----------------------------------------------------------------------------
// Prompt Building — keyword/SEO research for each shop niche
// -----------------------------------------------------------------------------

fn build_research_prompt(shop: &ShopConfig, already_used: &[String], pages: &[crate::catalog::Target], hook_research: &str, styles: &[PastStyle]) -> String {
    let now = chrono::Utc::now();
    let lead = lead_format_avoiding(shop.id, now, styles);
    let lead_hook = lead_hook_pattern(styles, now);
    let banned_patterns = recent_patterns(styles, 2);
    let style_memory = style_memory_block(styles, &banned_patterns);
    let patterns_text: String = HOOK_PATTERNS
        .iter()
        .enumerate()
        .map(|(i, (name, ex))| format!("           {}) {}: \"{}\"\n", i + 1, name, ex))
        .collect();
    let avoid = if already_used.is_empty() {
        String::new()
    } else {
        format!("\nDo NOT repeat these recent topics: {}.\n", already_used.join(" | "))
    };
    let pages_text = if pages.is_empty() {
        String::new()
    } else {
        let list: Vec<String> = pages.iter().map(|t| format!("- {} ({})", t.path, t.label)).collect();
        format!(
            "\nEach video must promote ONE real page of the website. Pages you may use (copy the path exactly, \
             use a different page for each video):\n{}\n",
            list.join("\n")
        )
    };
    let n = crate::models::videos_per_shop();
    let buyer_direction = if shop.id == "beauty" {
        "For beauty buying posts, name the exact product or recognizable short name in the opening and answer one concrete buying question early. Compare pack sizes, unit prices from a dated source, textures or application steps using only supported facts. Do not invent packaging, prices, firsthand tests or results. Link only to a matching page from the configured catalog."
    } else {
        ""
    };
    format!(
        "You are a short-video director and copywriter for an affiliate shop.\n\
         Shop: {name}\nNiche: {niche}\nWebsite: {site}\n{avoid}{pages}{hooks}\n{buyer_direction}\n\
         Plan {n} vertical videos (15-22 seconds, short beats long: viewers must watch to the end) with an energetic, friendly voice-over (quick, like a friend \
         telling you something they just found out), pictures and short on-screen text, for TikTok, Instagram Reels, \
         Facebook Reels, Pinterest and YouTube Shorts. \
         Each video must teach or solve ONE specific thing and end by sending viewers to the page.\n\n\
         Pick ONE format per video (use different formats): {formats}.\n\
         The FIRST video must use the format \"{lead}\".{season}\n\
         Structure: hook (first 2 seconds), then 3 to 5 quick shots (one idea each, follow the format: a list, a mini story, \
         myth then fact, or a question whose answer comes last), then a short call to action.\n\
         LOOP: the last spoken line must lead straight back into the hook, so a viewer who keeps watching hears it as one \
         sentence (e.g. last line \"...and that's why\" -> hook \"your serum isn't working\"). Put the call to action just before it.\n\n\
         THE HOOK decides everything: most viewers swipe away in the first 2 seconds.\n\
         - Write 3 hook options in \"hook_options\", each with a DIFFERENT pattern from this list, then copy the strongest into \"hook\" \
           and its pattern name into \"hook_pattern\":\n{patterns}\
         - The FIRST video's hook must use the pattern \"{lead_hook}\". Do not end more than one hook in a question mark.\n{style_memory}\
         - The hook is the FIRST spoken line and is shown big from the very first frame. Max 8 words, under 2 seconds to say.\n\
         - It talks to the viewer (you, your) or names a specific problem, and creates tension or curiosity.\n\
         - Never start with: hey, hi, hello, welcome, today, in this video, let's, here are, here's, did you know, so. \
           Only exception: a \"secret-code\" hook may start with \"Did you know\" when it reveals a real hidden rule or code.\n\
         - \"authority\" hooks only when the destination page names that real source (a brand, a study, a published guide). \
           Never invent experts, pharmacists or doctors.\n\
         - For Parent Shop, avoid opening with a brand or product name. Pay off the hook in the first shot.\n\
         - For Beauty Shop: the hook names a VISIBLE problem or a surprising result the viewer can picture \
           (e.g. \"Your sunscreen is why your makeup pills\", \"Stop putting snail mucin on dry skin\"), \
           or calls out a mistake with the product. Never vague (\"secrets\", \"you've been missing\") without saying what.\n\
         - Shot 1 pays off the hook at once. Use the remaining shots to explain the answer or show a useful trade-off.\n\n\
         Rules:\n\
         - Honest and useful. No medical or health claims (never say cure, heal, treat, guaranteed, \
           clinically proven, miracle), no fake before/after, no prices, no brand claims you cannot know.\n\
         - Voice lines: plain spoken English, 5 to 16 words each, sound like a friend talking. Whole voice-over 30 to 55 words (15 to 22 seconds; under 28 or over 70 is rejected).\n\
         - On-screen text: max 7 words, adds to the voice (not a copy of it).\n\
         - footage_query: 2 to 4 concrete English words a stock video site can find \
           (people, hands, objects, places; e.g. \"woman applying moisturizer\", \"baby stroller park\"). \
           Never brand names, never text, never \"product\".\n\
         - image_prompt: describe ONE realistic photo for the shot in 15 to 35 words: the person (age, look),            the action with hands and objects, the place, light and camera angle. No text, signs, logos or brand names. \
           For Beauty Shop: adults only (never babies or children); every picture shows the KIND of product the shot \
           talks about (e.g. a small glass serum bottle with dropper, a squeeze tube of lip balm, a jar of toner pads, \
           a sheet mask on the face, a sunscreen tube) in hands or on skin, close-up, bright bathroom or vanity. \
           Face cream is shown on the back of a hand or on the cheek, never on a fingertip beside the face.
         - Caption: first line is a hook, then 1-2 sentences of value, under 300 characters. No links, no hashtags inside.\n\
         - comment_question: one short, easy question viewers can answer in ONE word in the comments \
           (e.g. \"Which one do you use, A or B?\"). Not a yes/no about buying.\n\
         - Hashtags: for Beauty Shop videos about a product page, always include amazonfinds and kbeauty.\n\n\
         Return ONLY this JSON (no markdown):\n\
         {{\"concepts\":[{{\n\
           \"title\": \"curiosity title under 60 characters that makes people need the answer and holds the main search keyword, e.g. The Sunscreen Mistake Ruining Your Skin Care (not 'Before You Buy X')\",\n\
           \"format\": \"one of the formats above\",\n\
           \"hook_options\": [\"3 hooks, 3 different patterns\"],\n\
           \"hook\": \"the strongest of the 3, max 8 words\",\n\
           \"hook_pattern\": \"the pattern name of the hook, from the list\",\n\
           \"comment_question\": \"short question for the comments\",\n\
           \"shots\": [{{\"voice\": \"spoken line\", \"on_screen\": \"short text\", \"footage_query\": \"stock search words\", \"image_prompt\": \"one realistic photo: who, doing what, where, camera angle\"}}],\n\
           \"cta\": \"short line before the loop line, name the product, then e.g. See the shade guide for the full list. Do not name a link location because the same video is shared across platforms\",\n\
           \"description\": \"the caption\",\n\
           \"target_path\": \"the page path from the list above, or empty if no list\",\n\
           \"hashtags\": [\"3 to 5 hashtags without the # sign\"],\n\
           \"keywords\": [\"3 to 5 search keywords\"]\n\
         }}]}}",
        name = shop.name, niche = shop.niche, site = shop.website(), avoid = avoid, pages = pages_text, n = n,
        hooks = hook_research,
        formats = shop_formats(shop.id).join(", "),
        lead = lead,
        patterns = patterns_text,
        lead_hook = lead_hook,
        style_memory = style_memory,
        season = seasonal_note(now.date_naive(), shop.id)
            .map(|s| format!("\nTimely angle (use it for one video if it fits a page): {}", s))
            .unwrap_or_default()
    )
}

/// Content pillars per shop, built from what each website does best (docs/SHOP_PLAN.md).
pub fn shop_formats(shop_id: &str) -> &'static [&'static str] {
    match shop_id {
        "beauty" => &BEAUTY_FORMATS,
        "parent" => &PARENT_FORMATS,
        _ => &VIDEO_FORMATS,
    }
}

const BEAUTY_FORMATS: [&str; 18] = [
    "X vs Y: which one for your skin type",
    "routine in steps",
    "is it real? how to spot a fake",
    "one ingredient explained",
    "3 mistakes to avoid",
    "before you buy",
    "myth vs fact",
    "POV mini-story",
    "one question, answer revealed at the end",
    "top 3 countdown",
    "stronger vs weak verdicts",
    "problem to ingredient cheat sheet",
    "routine by age: 20s, 30s, 40s",
    "color-code or secret rule",
    "payoff first: result in the first 2 seconds",
    // Competitor study, 23 Dec 2026: small K-beauty channels got their biggest Shorts from these.
    "one product type ranked, best pick last",
    "best pick for each skin concern",
    "worth the hype or skip it: who it suits and who it does not",
];

const PARENT_FORMATS: [&str; 10] = [
    "safety warning most parents miss",
    "best pick for this age",
    "travel hack",
    "satisfying demo: how it works",
    "X vs Y: which one fits your home",
    "3 mistakes to avoid",
    "myth vs fact",
    "POV mini-story",
    "one question, answer revealed at the end",
    "top 3 countdown",
];

/// The format the first video must use. Changes every 12 hours, so the two daily
/// loops and the following days walk through every pillar in turn.
pub fn lead_format(shop_id: &str, now: chrono::DateTime<chrono::Utc>) -> &'static str {
    use chrono::Timelike;
    let list = shop_formats(shop_id);
    let half_days = (now.timestamp() / 86_400) * 2 + i64::from(now.hour() >= 12);
    list[(half_days as usize) % list.len()]
}

/// Hook patterns the AI picks from (name, example). The names are stored with each video.
pub const HOOK_PATTERNS: [(&str, &str); 16] = [
    ("call-out", "Dry skin? Stop doing this."),
    ("mistake", "You're putting sunscreen on wrong."),
    ("curiosity", "Nobody tells you this about snail mucin."),
    ("number", "One step decides if your serum works."),
    ("contrarian", "Your expensive serum is wasted without this."),
    ("pov", "POV: your toddler just opened the baby gate."),
    ("result-first", "This is the gate my toddler finally can't open."),
    ("challenge", "Only one of these is the real one."),
    // Example short-form hook patterns; adapt them to your niche.
    ("verdict", "Viral K-beauty: stronger or weak?"),
    ("cheat-sheet", "Save this before you buy serum."),
    // Only when the destination page names a real source; never forced as the lead pattern.
    ("authority", "What Korean pharmacists pair with retinal."),
    ("desire-vs-obstacle", "Skin care without the clinic price."),
    // The one pattern allowed to open with "did you know".
    ("secret-code", "K-beauty packaging is color-coded."),
    ("skip-this", "Don't want skin care? Skip this."),
    // Competitor study, 23 Dec 2026.
    ("ranking", "Korean toner pads, ranked for oily skin."),
    ("concern-match", "Oily or dry? You need different toners."),
];

/// The hook pattern that may open with "did you know" (a hidden rule or code reveal).
pub const SECRET_CODE_PATTERN: &str = "secret-code";
/// A pattern that needs a real, named source on the page, so it is never forced as the lead.
const NEEDS_SOURCE_PATTERN: &str = "authority";

/// What an earlier video looked like (for avoiding repeats). Newest last.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PastStyle {
    pub hook: String,
    pub pattern: String,
    pub format: String,
}

/// Normalise a pattern name the AI wrote ("Mistake / warning" -> "mistake").
pub fn pattern_key(p: &str) -> String {
    let p = p.trim().to_lowercase();
    // "Skip this" / "secret_code" -> "skip-this" / "secret-code".
    let dashed = p.replace([' ', '_'], "-");
    HOOK_PATTERNS
        .iter()
        .map(|(n, _)| *n)
        .find(|n| p.starts_with(n) || p.contains(n) || dashed.contains(n))
        .unwrap_or(p.as_str())
        .to_string()
}

/// The hook patterns of the last `n` videos (to forbid them for the next one).
pub fn recent_patterns(styles: &[PastStyle], n: usize) -> Vec<String> {
    let mut v: Vec<String> = styles.iter().rev().filter(|s| !s.pattern.is_empty()).take(n).map(|s| pattern_key(&s.pattern)).collect();
    v.dedup();
    v
}

/// The hook pattern used least lately; ties broken by the half-day so it still rotates.
pub fn lead_hook_pattern(styles: &[PastStyle], now: chrono::DateTime<chrono::Utc>) -> &'static str {
    use chrono::Timelike;
    let recent: Vec<String> = styles.iter().rev().take(12).map(|s| pattern_key(&s.pattern)).collect();
    let n = HOOK_PATTERNS.len();
    let start = (((now.timestamp() / 86_400) * 2 + i64::from(now.hour() >= 12)) as usize) % n;
    (0..n)
        .map(|k| HOOK_PATTERNS[(start + k) % n].0)
        .filter(|name| *name != NEEDS_SOURCE_PATTERN)
        .min_by_key(|name| {
            let uses = recent.iter().filter(|r| r == name).count();
            let last = recent.iter().position(|r| r == name).map(|p| 100 - p).unwrap_or(0);
            (uses, last)
        })
        .unwrap_or(HOOK_PATTERNS[0].0)
}

/// Like lead_format, but skips formats used by the last 4 videos.
pub fn lead_format_avoiding(shop_id: &str, now: chrono::DateTime<chrono::Utc>, styles: &[PastStyle]) -> &'static str {
    let list = shop_formats(shop_id);
    let used: Vec<String> = styles.iter().rev().take(4).map(|s| s.format.trim().to_lowercase()).collect();
    let first = lead_format(shop_id, now);
    let start = list.iter().position(|f| *f == first).unwrap_or(0);
    (0..list.len())
        .map(|k| list[(start + k) % list.len()])
        .find(|f| !used.contains(&f.to_lowercase()))
        .unwrap_or(first)
}

/// Prompt lines that show the recent hooks and formats and forbid repeating them.
fn style_memory_block(styles: &[PastStyle], banned_patterns: &[String]) -> String {
    let recent: Vec<&PastStyle> = styles.iter().rev().take(10).collect();
    if recent.is_empty() {
        return String::new();
    }
    let hooks: Vec<String> = recent.iter().filter(|s| !s.hook.is_empty()).map(|s| format!("\"{}\"", s.hook)).collect();
    let formats: Vec<String> = recent.iter().filter(|s| !s.format.is_empty()).map(|s| s.format.clone()).take(4).collect();
    let mut out = String::new();
    if !hooks.is_empty() {
        out.push_str(&format!("         - Our last hooks (never reuse their wording or opening words): {}\n", hooks.join(", ")));
    }
    if !banned_patterns.is_empty() {
        out.push_str(&format!("         - Do NOT use these hook patterns now (used by the last videos): {}\n", banned_patterns.join(", ")));
    }
    if !formats.is_empty() {
        out.push_str(&format!("         - Formats used lately (pick others): {}\n", formats.join(", ")));
    }
    out
}

/// Why a concept repeats the recent style (same opening words or same pattern as the last video).
pub fn repeats_recent(c: &VideoConcept, styles: &[PastStyle]) -> Option<String> {
    let opening = |h: &str| -> String {
        h.to_lowercase().split(|ch: char| !ch.is_alphanumeric() && ch != '\'').filter(|w| !w.is_empty()).take(3).collect::<Vec<_>>().join(" ")
    };
    let mine = opening(&c.hook);
    if !mine.is_empty() {
        if let Some(s) = styles.iter().rev().take(10).find(|s| opening(&s.hook) == mine) {
            return Some(format!("hook \"{}\" opens like the recent hook \"{}\"", c.hook, s.hook));
        }
    }
    let last = recent_patterns(styles, 1);
    if !c.hook_pattern.is_empty() && last.first() == Some(&pattern_key(&c.hook_pattern)) {
        return Some(format!("hook pattern \"{}\" was used by the last video", c.hook_pattern));
    }
    None
}

/// A shopping moment coming up within about two weeks, if any.
pub fn seasonal_note(d: chrono::NaiveDate, shop_id: &str) -> Option<String> {
    use chrono::Datelike;
    let beauty = shop_id == "beauty";
    let (m, day) = (d.month(), d.day());
    // US Thanksgiving = 4th Thursday of November; Black Friday the day after.
    let first = chrono::NaiveDate::from_ymd_opt(d.year(), 11, 1)?;
    let to_thu = (3 + 7 - first.weekday().num_days_from_monday() as i64) % 7; // days to 1st Thursday (Mon=0, Thu=3)
    let thanksgiving = first + chrono::Duration::days(to_thu + 21);
    let black_friday = thanksgiving + chrono::Duration::days(1);
    let days_to_bf = (black_friday - d).num_days();
    if (-4..=14).contains(&days_to_bf) {
        return Some(if beauty {
            "Black Friday / Cyber Monday: skincare worth stocking up on, gift sets, what NOT to panic-buy".into()
        } else {
            "Black Friday / Cyber Monday: big baby gear worth buying on sale, what to check before buying".into()
        });
    }
    let s = match (m, day) {
        (12, 1..=24) => if beauty { "Christmas: skincare gifts and stocking fillers, gifts for a skincare beginner" } else { "Christmas: gift ideas by child's age, safe toys" },
        (12, 25..=31) | (1, 1..=10) => if beauty { "New Year skin reset: simple routine, winter dry skin" } else { "New year routines: sleep, home safety check, decluttering kids' rooms" },
        (2, 1..=14) => if beauty { "Valentine's Day: glowing skin and lip care, gift ideas" } else { "Valentine's: easy family activities, rainy-day play" },
        (3, 15..=31) | (4, _) => if beauty { "Spring: switch to lighter skincare, sunscreen habit" } else { "Spring: outdoor play, garden and pool safety" },
        (6, _) | (7, _) => if beauty { "Summer: sunscreen, oil control, travel-size routine" } else { "Summer: travel with kids, pool and water safety" },
        (8, _) => if beauty { "Back to school/work: five-minute morning routine" } else { "Back to school: routines, kids' room and desk setup" },
        (10, 15..=31) => if beauty { "Halloween and autumn: skin barrier for colder weather" } else { "Halloween and autumn: safe costumes, rainy-day play" },
        _ => return None,
    };
    Some(s.into())
}

/// Story formats the AI may pick from. Each one gives a video a clear direction.
pub const VIDEO_FORMATS: [&str; 7] = [
    "3 mistakes to avoid",
    "routine in steps",
    "before you buy",
    "problem then fix",
    "myth vs fact",
    "how to choose",
    "quick hack",
];

/// Words that must never appear in a script or caption (health claims, hype).
/// ("treat"/"treatment" are allowed: "spot treatment" and "a little treat" are normal words here.)
const BANNED_WORDS: [&str; 19] = [
    "cure", "cures", "cured", "heal", "heals", "healing", "guaranteed", "guarantee",
    "clinically proven", "miracle", "prescription", "fda", "doctor recommended", "dermatologist recommended",
    // Nobody here has tested the products (a Reel once said "We tested the viral collagen masks").
    "we tested", "i tested", "we tried", "i tried", "our tests",
];

/// Trim and swap fancy dashes, quotes and symbols for plain ones (fonts and voices handle them better).
fn plain(s: &str) -> String {
    s.trim()
        .replace(['\u{2010}', '\u{2011}', '\u{2012}'], "-")
        .replace(['\u{2013}', '\u{2014}'], " - ")
        .replace(['\u{2018}', '\u{2019}'], "'")
        .replace(['\u{201C}', '\u{201D}'], "\"")
        .replace('\u{2026}', "...")
        .replace('\u{00D7}', "x")
        .replace("  ", " ")
}

fn word_count(s: &str) -> usize {
    s.split_whitespace().count()
}

/// Openings that make people swipe away (greetings, warm-up words). Returns the one found.
pub fn weak_hook(hook: &str) -> Option<&'static str> {
    const WEAK: [&str; 15] = [
        "hey", "hi", "hello", "welcome", "today", "in this video", "this video", "let's", "lets",
        "here are", "here's", "heres", "did you know", "so", "in today's",
    ];
    let h = hook.trim().to_lowercase().replace('\u{2019}', "'");
    let words: Vec<&str> = h.split(|c: char| c.is_whitespace() || c == ',' || c == '!' || c == '.').filter(|w| !w.is_empty()).collect();
    let joined = words.join(" ");
    WEAK.iter().copied().find(|w| joined == *w || joined.starts_with(&format!("{} ", w)))
}

/// Like weak_hook, but a "secret-code" hook may open with "did you know" (it reveals a hidden rule).
pub fn weak_hook_for(hook: &str, hook_pattern: &str) -> Option<&'static str> {
    match weak_hook(hook) {
        Some("did you know") if pattern_key(hook_pattern) == SECRET_CODE_PATTERN => None,
        other => other,
    }
}

/// Check one concept against the rules in the prompt. Returns the reasons it fails.
/// Also tidies small things (hashtags without '#', trimmed text, old fields filled from shots).
pub fn check_concept(c: &mut VideoConcept) -> Result<(), Vec<String>> {
    let mut why: Vec<String> = Vec::new();
    c.title = plain(&c.title);
    c.hook = plain(&c.hook);
    c.cta = plain(&c.cta);
    c.description = plain(&c.description);
    c.comment_question = plain(&c.comment_question);
    c.hook_pattern = pattern_key(&c.hook_pattern);
    c.hashtags = c.hashtags.iter()
        .map(|h| h.trim().trim_start_matches('#').replace(' ', ""))
        .filter(|h| !h.is_empty())
        .collect();
    c.hashtags.dedup();
    for s in c.shots.iter_mut() {
        s.voice = plain(&s.voice);
        s.on_screen = plain(&s.on_screen);
        s.footage_query = plain(&s.footage_query);
        s.image_prompt = plain(&s.image_prompt);
    }

    if c.title.is_empty() || c.title.chars().count() > 70 { why.push("title empty or over 70 characters".into()); }
    if c.hook.is_empty() || word_count(&c.hook) > 9 { why.push("hook empty or over 9 words".into()); }
    if let Some(w) = weak_hook_for(&c.hook, &c.hook_pattern) { why.push(format!("weak hook: starts with \"{}\" (start with the viewer's problem or a surprise)", w)); }
    if !(3..=5).contains(&c.shots.len()) { why.push(format!("{} shots (need 3 to 5)", c.shots.len())); }
    for (i, s) in c.shots.iter().enumerate() {
        let w = word_count(&s.voice);
        if !(4..=20).contains(&w) { why.push(format!("shot {} voice has {} words (need 4 to 20)", i + 1, w)); }
        if s.on_screen.is_empty() || word_count(&s.on_screen) > 8 { why.push(format!("shot {} on-screen text empty or over 8 words", i + 1)); }
        let q = word_count(&s.footage_query);
        if !(1..=5).contains(&q) { why.push(format!("shot {} footage search has {} words (need 1 to 5)", i + 1, q)); }
    }
    let voice_words: usize = c.shots.iter().map(|s| word_count(&s.voice)).sum::<usize>() + word_count(&c.cta);
    if c.shots.len() >= 3 && !(28..=70).contains(&voice_words) {
        why.push(format!("voice-over is {} words (need 28 to 70, about 15-22 s)", voice_words));
    }
    if c.cta.is_empty() { why.push("no call to action".into()); }
    if c.description.is_empty() || c.description.chars().count() > 400 { why.push("caption empty or over 400 characters".into()); }
    if c.description.contains("http") || c.description.contains("www.") { why.push("caption contains a link".into()); }
    if !(2..=8).contains(&c.hashtags.len()) { why.push(format!("{} hashtags (need 2 to 8)", c.hashtags.len())); }

    let mut all_text = format!(" {} {} {} {} ", c.title, c.hook, c.cta, c.description);
    for s in &c.shots { all_text.push_str(&format!(" {} {} ", s.voice, s.on_screen)); }
    let lower = all_text.to_lowercase();
    for w in BANNED_WORDS.iter() {
        let hit = if w.contains(' ') {
            lower.contains(w)
        } else {
            lower.split(|ch: char| !ch.is_alphanumeric()).any(|t| t == *w)
        };
        if hit { why.push(format!("banned word \"{}\"", w.trim())); }
    }

    if !why.is_empty() {
        return Err(why);
    }
    // Keep the older fields filled so the current video maker still works.
    c.script_lines = c.shots.iter().map(|s| s.on_screen.clone()).collect();
    if !c.cta.is_empty() { c.script_lines.push(c.cta.clone()); }
    if c.footage_query.trim().is_empty() {
        c.footage_query = c.shots.first().map(|s| s.footage_query.clone()).unwrap_or_default();
    }
    Ok(())
}

/// Keep only concepts that pass the checks; return the reasons for the rest.
fn keep_good(concepts: Vec<VideoConcept>) -> (Vec<VideoConcept>, Vec<String>) {
    let mut good = Vec::new();
    let mut bad = Vec::new();
    for mut c in concepts {
        match check_concept(&mut c) {
            Ok(()) => good.push(c),
            Err(why) => bad.push(format!("\"{}\": {}", c.title, why.join("; "))),
        }
    }
    (good, bad)
}

/// Pages already promoted lately by this shop (so videos do not repeat).
fn recent_paths(shop_id: &str) -> Vec<String> {
    let mut v: Vec<String> = crate::store::load_all::<VideoConcept>("concepts")
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c.shop == shop_id && !c.target_path.is_empty())
        .map(|c| c.target_path)
        .collect();
    let n = v.len();
    if n > 30 { v.drain(0..n - 30); }
    v
}

/// Make sure every concept points to a real page: keep the AI's choice when it
/// is in the list (and not already taken), otherwise hand out the next free page.
pub fn fix_targets(concepts: &mut [VideoConcept], pages: &[crate::catalog::Target]) {
    if pages.is_empty() {
        for c in concepts.iter_mut() { c.target_path.clear(); }
        return;
    }
    let mut taken: Vec<String> = Vec::new();
    // 1st pass: keep every valid, not-yet-taken choice of the AI.
    let mut keep = vec![false; concepts.len()];
    for (i, c) in concepts.iter().enumerate() {
        if pages.iter().any(|p| p.path == c.target_path) && !taken.contains(&c.target_path) {
            taken.push(c.target_path.clone());
            keep[i] = true;
        }
    }
    // 2nd pass: give the others the next free page.
    for (i, c) in concepts.iter_mut().enumerate() {
        if keep[i] {
            continue;
        }
        c.target_path = pages
            .iter()
            .find(|p| !taken.contains(&p.path))
            .or_else(|| pages.first())
            .map(|p| p.path.clone())
            .unwrap_or_default();
        taken.push(c.target_path.clone());
    }
}

/// Hook/pattern/format of this shop's last 10 local ideas (newest last).
fn recent_styles(shop_id: &str) -> Vec<PastStyle> {
    let mut v: Vec<PastStyle> = crate::store::load_all::<VideoConcept>("concepts")
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c.shop == shop_id && !c.hook.is_empty())
        .map(|c| PastStyle { hook: c.hook, pattern: c.hook_pattern, format: c.format })
        .collect();
    let n = v.len();
    if n > 10 { v.drain(0..n - 10); }
    v
}

/// Titles already made today for this shop, so Gemini does not repeat itself.
fn recent_titles(shop_id: &str) -> Vec<String> {
    let mut v: Vec<String> = crate::store::load_all::<VideoConcept>("concepts")
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c.shop == shop_id)
        .map(|c| c.title)
        .collect();
    let n = v.len();
    if n > 12 { v.drain(0..n - 12); }
    v
}

// -----------------------------------------------------------------------------
// Gemini Research (Primary)
// -----------------------------------------------------------------------------

/// Ask Gemini for text. Tries every registered key and every model in the chain.
/// The key travels in a header (never in the URL, so it cannot leak into error text or logs).
pub async fn gemini_generate_text(client: &Client, prompt: &str, want_json: bool) -> Result<String, String> {
    let keys = rotated_keys("GEMINI");
    if keys.is_empty() {
        return Err("GEMINI_API_KEY not set".to_string());
    }
    let mut body = serde_json::json!({
        "contents": [{ "parts": [{ "text": prompt }] }],
        "generationConfig": { "temperature": 0.8, "maxOutputTokens": 8192 }
    });
    if want_json {
        body["generationConfig"]["responseMimeType"] = serde_json::json!("application/json");
    }

    let mut errs: Vec<String> = Vec::new();
    for key in &keys {
        for model in GEMINI_MODELS.iter() {
            let url = format!("https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent", model);
            // 429/503 are usually short spikes: wait a little and try the same model again.
            for attempt in 0..2u32 {
                let resp = match client.post(&url).header("x-goog-api-key", key).json(&body).send().await {
                    Ok(r) => r,
                    Err(e) => { errs.push(format!("{}: request failed ({})", model, e.without_url())); break; }
                };
                let status = resp.status();
                let value: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
                if !status.is_success() {
                    let msg = value["error"]["message"].as_str().unwrap_or("unknown error");
                    let short: String = msg.chars().take(120).collect();
                    errs.push(format!("{}: HTTP {} {}", model, status.as_u16(), short));
                    if (status.as_u16() == 503 || status.as_u16() == 429) && attempt < 1 {
                        tokio::time::sleep(std::time::Duration::from_secs(3 + 5 * attempt as u64)).await;
                        continue;
                    }
                    break; // try the next model / key
                }
                // Join every text part (thinking models can return several parts).
                let text: String = value["candidates"][0]["content"]["parts"]
                    .as_array()
                    .map(|parts| parts.iter()
                        .filter(|p| !p["thought"].as_bool().unwrap_or(false))
                        .filter_map(|p| p["text"].as_str())
                        .collect::<Vec<_>>().join(""))
                    .unwrap_or_default();
                if text.trim().is_empty() {
                    errs.push(format!("{}: empty answer", model));
                    break;
                }
                return Ok(text);
            }
        }
    }
    Err(format!("Gemini failed: {}", errs.join(" | ")))
}
// -----------------------------------------------------------------------------
// Parse AI response text into VideoConcepts
// -----------------------------------------------------------------------------

fn parse_concepts_from_text(text: &str, shop_id: &str, source: &str) -> Result<Vec<VideoConcept>, String> {
    let json_text = extract_json(text);

    // Take the FIRST complete JSON value; the AI sometimes adds text after it.
    let start = json_text.find(|c| c == '{' || c == '[').unwrap_or(0);
    let parsed: serde_json::Value = match serde_json::Deserializer::from_str(&json_text[start..])
        .into_iter::<serde_json::Value>()
        .next()
    {
        Some(Ok(v)) => v,
        Some(Err(e)) => {
            let snippet: String = json_text.chars().take(300).collect();
            crate::logger::warn(&format!("AI answer was not valid JSON ({}). Start of answer: {}", e, snippet));
            return Err(format!("Failed to parse AI response as JSON: {}", e));
        }
        None => return Err("AI returned an empty answer".to_string()),
    };

    // Accept {"concepts":[...]}, a bare [...], or the first list inside the object.
    let concepts_array = parsed
        .get("concepts")
        .and_then(|v| v.as_array())
        .or_else(|| parsed.as_array())
        .or_else(|| parsed.as_object().and_then(|o| o.values().find_map(|v| v.as_array())))
        .ok_or_else(|| {
            let snippet: String = json_text.chars().take(300).collect();
            crate::logger::warn(&format!("AI answer had no list of concepts. Start of answer: {}", snippet));
            "No 'concepts' array in AI response".to_string()
        })?;

    let mut concepts = Vec::new();
    for item in concepts_array {
        let concept = VideoConcept {
            id: uuid::Uuid::new_v4().to_string(),
            shop: shop_id.to_string(),
            title: item.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            description: item.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            hashtags: item.get("hashtags")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
                .unwrap_or_default(),
            keywords: item.get("keywords")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
                .unwrap_or_default(),
            platforms: item.get("platforms")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
                .unwrap_or_else(|| vec!["tiktok".to_string(), "instagram".to_string(), "facebook".to_string(), "pinterest".to_string(), "youtube".to_string()]),
            post_time_utc: item.get("post_time_utc").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            seo_score: item.get("seo_score").and_then(|v| v.as_u64()).unwrap_or(50) as u32,
            source: source.to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
            hook: item.get("hook").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            script_lines: item.get("script_lines")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
                .unwrap_or_default(),
            footage_query: item.get("footage_query").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            target_path: item.get("target_path").and_then(|v| v.as_str()).unwrap_or("").trim().to_string(),
            format: item.get("format").and_then(|v| v.as_str()).unwrap_or("").trim().to_string(),
            shots: item.get("shots")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().map(|s| crate::models::Shot {
                    voice: s.get("voice").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    on_screen: s.get("on_screen").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    footage_query: s.get("footage_query").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    image_prompt: s.get("image_prompt").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                }).collect())
                .unwrap_or_default(),
            cta: item.get("cta").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            hook_pattern: item.get("hook_pattern").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            comment_question: item.get("comment_question").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            short_forms: Vec::new(),
        };
        if concept.title.trim().is_empty() { continue; }
        concepts.push(concept);
    }

    if concepts.is_empty() {
        return Err("AI returned empty concepts array".to_string());
    }

    Ok(concepts)
}

/// Extract JSON from text that may be wrapped in markdown code blocks
fn extract_json(text: &str) -> String {
    let text = text.trim();
    if let Some(start) = text.find("```json") {
        if let Some(end) = text[start + 7..].find("```") {
            return text[start + 7..start + 7 + end].trim().to_string();
        }
    }
    if let Some(start) = text.find("```") {
        if let Some(end) = text[start + 3..].find("```") {
            return text[start + 3..start + 3 + end].trim().to_string();
        }
    }
    // No code fence: hand back the text as is. The caller reads the first complete
    // JSON value from the first '{' or '[' and ignores anything after it.
    text.to_string()
}


// -----------------------------------------------------------------------------
// Main research function - walks the providers until one gives usable ideas
// -----------------------------------------------------------------------------

/// The provider refused the prompt for its size (HTTP 413), so a shorter one may work.
fn too_large(error: &str) -> bool {
    error.contains("HTTP 413")
}

async fn research_shop(client: &Client, shop: &ShopConfig) -> Result<Vec<VideoConcept>, String> {
    research_shop_avoiding(client, shop, &[], &[], &[]).await
}

/// Like research_shop, plus titles and pages to avoid that live elsewhere (B2 slot
/// history), so GitHub, which keeps no local files, does not repeat recent videos.
pub async fn research_shop_avoiding(
    client: &Client,
    shop: &ShopConfig,
    extra_titles: &[String],
    extra_paths: &[String],
    extra_styles: &[PastStyle],
) -> Result<Vec<VideoConcept>, String> {
    let all_pages = crate::catalog::load_targets(client, shop).await;
    let day = (chrono::Utc::now().timestamp() / 86_400) as usize;
    let mut used_paths = recent_paths(shop.id);
    used_paths.extend(extra_paths.iter().cloned());
    let mut used_titles = recent_titles(shop.id);
    used_titles.extend(extra_titles.iter().cloned());
    let mut pages = crate::catalog::choose(&all_pages, &used_paths, 8, day);
    if shop.id == "beauty" {
        let featured: Vec<_> = crate::catalog::BUYER_TEST_PATHS
            .iter()
            .filter(|path| !used_paths.iter().any(|used| used == **path))
            .filter_map(|path| all_pages.iter().find(|page| page.path == *path).cloned())
            .collect();
        pages.retain(|page| !featured.iter().any(|pick| pick.path == page.path));
        pages.splice(..0, featured);
        pages.truncate(8);
    }
    if shop.id == "beauty" && pages.is_empty() {
        return Err("No verified Skin Care destinations in the sitemap or its cache".into());
    }
    let top = crate::hooks::top_shorts(client, shop.id).await;
    let mut styles = recent_styles(shop.id);
    styles.extend(extra_styles.iter().cloned());
    let rivals = crate::competitors::top(client, shop.id).await;
    let labels: Vec<String> = pages.iter().map(|p| p.label.clone()).collect();
    let searches = crate::keywords::suggestions(client, shop.id, &labels).await;
    let own = crate::performance::prompt_block(client, shop.id).await;
    let research_blocks = format!(
        "{}{}{}{}{}",
        own,
        crate::hooks::prompt_block(&top),
        crate::hooks::bank_prompt_block(&crate::hooks::hook_bank(shop.id)),
        crate::competitors::prompt_block(&rivals),
        crate::keywords::prompt_block(&searches)
    );
    let prompt = build_research_prompt(shop, &used_titles, &pages, &research_blocks, &styles);
    // For a provider that finds the full prompt too large (Groq's free tier allows 8,000 tokens
    // a minute): the same rules and pages, with only our own results as research.
    let short_prompt = build_research_prompt(shop, &used_titles, &pages, &own, &styles);
    let mut failures: Vec<String> = Vec::new();
    for provider in PROVIDER_ORDER.iter() {
        if collect_provider_keys(provider).is_empty() {
            continue;
        }
        // Two tries per provider: if the first answer is broken or breaks the rules,
        // ask the same provider again and tell it what was wrong.
        let mut base = &prompt;
        let mut ask = prompt.clone();
        for attempt in 0..2u32 {
            let mut answer = ask_provider(client, provider, &ask).await;
            if std::ptr::eq(base, &prompt) && answer.as_ref().err().is_some_and(|e| too_large(e)) {
                crate::logger::info(&format!("{}: prompt too large for {}, asking with the short one", provider, shop.name));
                base = &short_prompt;
                ask = short_prompt.clone();
                answer = ask_provider(client, provider, &ask).await;
            }
            let text = match answer {
                Ok(t) => t,
                Err(e) => {
                    crate::logger::warn(&format!("{} failed for {}: {}", provider, shop.name, e));
                    failures.push(format!("{}: {}", provider, e));
                    break; // network/key problem: next provider
                }
            };
            let problem = match parse_concepts_from_text(&text, shop.id, &provider.to_lowercase()) {
                Ok(concepts) => {
                    let (mut good, mut bad) = keep_good(concepts);
                    if shop.id == "beauty" {
                        good.retain(|c| {
                            let listed = pages.iter().any(|page| page.path == c.target_path);
                            if !listed {
                                bad.push(format!("{} needs an exact matching destination from the page list", c.title));
                            }
                            listed
                        });
                    }
                    for b in &bad {
                        crate::logger::warn(&format!("{} idea dropped for {}: {}", provider, shop.name, b));
                    }
                    // Prefer ideas that do not repeat the last hooks; on the last try take any good one.
                    let repeats: Vec<String> = good.iter().filter_map(|c| repeats_recent(c, &styles)).collect();
                    let fresh: Vec<VideoConcept> = good.iter().filter(|c| repeats_recent(c, &styles).is_none()).cloned().collect();
                    if !fresh.is_empty() || (attempt == 1 && !good.is_empty()) {
                        let mut keep = if fresh.is_empty() { good } else { fresh };
                        // Two beauty scripts may cover different questions about the same item.
                        // Preserve their destinations even when both point to the same page.
                        if shop.id != "beauty" {
                            fix_targets(&mut keep, &pages);
                        }
                        // Marketing -> posting: real search phrases go onto every video's
                        // keywords (used as tags + "Related searches" lines when posting).
                        for c in keep.iter_mut() {
                            let page = pages.iter().find(|p| p.path == c.target_path).map(|p| p.label.clone()).unwrap_or_default();
                            let text = format!("{} {} {} {}", c.title, c.hook, c.description, page);
                            crate::keywords::attach(&mut c.keywords, &text, &searches);
                        }
                        return Ok(keep);
                    }
                    if !good.is_empty() {
                        format!("every idea repeats our recent style: {}", repeats.join(" || "))
                    } else {
                        format!("every idea broke the rules: {}", bad.join(" || "))
                    }
                }
                Err(e) => e,
            };
            crate::logger::warn(&format!("{} gave unusable ideas for {} (try {}): {}", provider, shop.name, attempt + 1, problem));
            failures.push(format!("{}: {}", provider, problem));
            let short: String = problem.chars().take(800).collect();
            ask = format!(
                "{}\n\nYour last answer was rejected: {}\nFix these problems and return ONLY the JSON.",
                base, short
            );
        }
    }
    if failures.is_empty() {
        return Err("no research key is set (add GEMINI_API_KEY to secrets.env)".to_string());
    }
    Err(format!("All research providers failed for {} ({})", shop.name, failures.join(" | ")))
}

// -----------------------------------------------------------------------------
// Plain functions (called by main.rs Tauri command wrappers)
// -----------------------------------------------------------------------------

/// Make today's concepts (VIDEOS_PER_SHOP per shop). No lock is held while the network is
/// busy, each shop is saved on its own, and one shop failing never throws away
/// the other shop's work.
/// Ask the AI for one shop's scripts and return them WITHOUT saving (for testing prompts).
pub fn research_preview(shop_id: &str) -> Result<Vec<VideoConcept>, String> {
    let shop = ALL_SHOPS.iter().find(|s| s.id == shop_id).ok_or_else(|| format!("unknown shop {}", shop_id))?;
    let client = crate::runtime::http_client();
    crate::runtime::block_on(research_shop(&client, shop))
}

pub fn research_daily_inner(_state: &PipelineState) -> Result<Vec<VideoConcept>, String> {
    let client = crate::runtime::http_client();
    let mut created: Vec<VideoConcept> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    for shop in crate::models::active_shops() {
        let have = crate::models::load_concepts_for_today()
            .unwrap_or_default()
            .iter()
            .filter(|c| c.shop == shop.id)
            .count();
        let want = crate::models::videos_per_shop() as usize;
        if have >= want {
            continue;
        }
        match crate::runtime::block_on(research_shop(&client, shop)) {
            Ok(list) => {
                let take: Vec<VideoConcept> = list.into_iter().take(want - have).collect();
                if let Err(e) = crate::models::save_concepts(&take) {
                    crate::logger::error(&format!("research: could not save concepts for {}: {}", shop.id, e));
                    errors.push(e.to_string());
                    continue;
                }
                crate::logger::info(&format!("research: {} concept(s) saved for {}", take.len(), shop.id));
                created.extend(take);
            }
            Err(e) => {
                crate::logger::error(&format!("research failed for {}: {}", shop.id, e));
                errors.push(e);
            }
        }
    }

    if created.is_empty() && !errors.is_empty() {
        return Err(errors.join(" | "));
    }
    Ok(created)
}

pub fn get_saved_concepts_inner() -> Result<Vec<VideoConcept>, String> {
    crate::models::load_concepts_for_today().map_err(|e| e.to_string())
}

pub fn get_concept_count_inner() -> Result<u32, String> {
    crate::models::concept_count_today().map_err(|e| e.to_string())
}

pub fn is_research_needed_inner() -> Result<bool, String> {
    let count = crate::models::concept_count_today().unwrap_or(0);
    Ok(count < crate::models::target_concepts())
}

#[cfg(test)]
mod pillar_tests {
    use super::*;

    #[test]
    fn each_shop_has_its_own_pillars_and_they_rotate_every_12_hours() {
        assert!(shop_formats("beauty").iter().any(|f| f.contains("fake")));
        assert!(shop_formats("parent").iter().any(|f| f.contains("safety")));
        let t = |s: &str| chrono::DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&chrono::Utc);
        let a = lead_format("beauty", t("2026-11-25T05:00:00Z"));
        let b = lead_format("beauty", t("2026-11-25T16:35:00Z"));
        let c = lead_format("beauty", t("2026-11-26T05:00:00Z"));
        assert_ne!(a, b);
        assert_ne!(b, c);
    }

    #[test]
    fn seasonal_moments() {
        let d = |y, m, dd| chrono::NaiveDate::from_ymd_opt(y, m, dd).unwrap();
        // Thanksgiving 2026 = Thu 26 Nov, Black Friday 27 Nov.
        assert!(seasonal_note(d(2026, 11, 25), "beauty").unwrap().contains("Black Friday"));
        assert!(seasonal_note(d(2026, 11, 13), "parent").unwrap().contains("Black Friday"));
        assert!(seasonal_note(d(2026, 11, 10), "parent").is_none());
        assert!(seasonal_note(d(2026, 12, 10), "parent").unwrap().contains("Christmas"));
        assert!(seasonal_note(d(2026, 9, 10), "beauty").is_none());
        // 2027: Thanksgiving Thu 25 Nov -> Black Friday 26 Nov.
        assert!(seasonal_note(d(2027, 11, 12), "beauty").unwrap().contains("Black Friday"));
        assert!(seasonal_note(d(2027, 11, 11), "beauty").is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weak_hooks_are_caught() {
        assert_eq!(weak_hook("Hey guys, quick tip"), Some("hey"));
        assert_eq!(weak_hook("In this video I show you"), Some("in this video"));
        assert_eq!(weak_hook("Here's why your serum fails"), Some("here's"));
        assert_eq!(weak_hook("So, dry skin?"), Some("so"));
        assert_eq!(weak_hook("Dry skin? Stop doing this."), None);
        assert_eq!(weak_hook("Sold out everywhere for a reason"), None, "only whole words count");
        // "did you know" is only allowed for a secret-code hook
        assert_eq!(weak_hook_for("Did you know K-beauty tubes are color-coded?", "curiosity"), Some("did you know"));
        assert_eq!(weak_hook_for("Did you know K-beauty tubes are color-coded?", "Secret code"), None);
        assert_eq!(weak_hook_for("Hey, did you know this?", "secret-code"), Some("hey"));
    }

    #[test]
    fn only_a_size_refusal_asks_for_the_short_prompt() {
        assert!(too_large("openai/gpt-oss-120b: HTTP 413 Request too large for model"));
        assert!(!too_large("openai/gpt-oss-120b: HTTP 429 Rate limit reached: Limit 8000, Requested 4684"));
    }

    #[test]
    fn study_hook_patterns_and_formats_are_offered() {
        for name in ["verdict", "cheat-sheet", "authority", "desire-vs-obstacle", "secret-code", "skip-this", "ranking", "concern-match"] {
            assert!(HOOK_PATTERNS.iter().any(|(n, _)| *n == name), "{name}");
        }
        assert_eq!(pattern_key("Skip this"), "skip-this");
        assert_eq!(pattern_key("desire vs obstacle"), "desire-vs-obstacle");
        assert_eq!(pattern_key("Mistake / warning"), "mistake");
        for f in ["stronger vs weak verdicts", "problem to ingredient cheat sheet", "routine by age: 20s, 30s, 40s",
                  "color-code or secret rule", "payoff first: result in the first 2 seconds",
                  "one product type ranked, best pick last", "best pick for each skin concern",
                  "worth the hype or skip it: who it suits and who it does not"] {
            assert!(shop_formats("beauty").contains(&f), "{f}");
        }
        // the authority pattern needs a real source, so it is never forced as the lead
        let t0: chrono::DateTime<chrono::Utc> = "2026-12-02T05:00:00Z".parse().unwrap();
        for h in 0..(HOOK_PATTERNS.len() as i64 * 2) {
            assert_ne!(lead_hook_pattern(&[], t0 + chrono::Duration::hours(12 * h)), "authority");
        }
        let p = build_research_prompt(&ALL_SHOPS[0], &[], &[], "", &[]);
        assert!(p.contains("15-22 seconds") && p.contains("30 to 55 words") && p.contains("amazonfinds and kbeauty"));
        assert!(p.contains("ONE word") && p.contains("Never invent experts"));
    }

    #[test]
    fn parses_the_normal_shape() {
        let t = r#"{"concepts":[{"title":"A","description":"d","hook":"h","script_lines":["x","y"],"hashtags":["t"],"keywords":["k"],"seo_score":90}]}"#;
        let c = parse_concepts_from_text(t, "beauty", "test").unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].script_lines.len(), 2);
        assert_eq!(c[0].hook, "h");
    }

    #[test]
    fn survives_text_after_the_json_and_code_fences() {
        let t = "```json
{\"concepts\":[{\"title\":\"A\"}]}
``` hope this helps {not json}";
        assert_eq!(parse_concepts_from_text(t, "beauty", "test").unwrap().len(), 1);
        let t2 = r#"{"concepts":[{"title":"A"}]} Extra notes {with braces}"#;
        assert_eq!(parse_concepts_from_text(t2, "beauty", "test").unwrap().len(), 1);
    }

    #[test]
    fn accepts_a_bare_list_and_skips_untitled_items() {
        let t = r#"[{"title":"A"},{"title":""},{"description":"no title"}]"#;
        let c = parse_concepts_from_text(t, "parent", "test").unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].shop, "parent");
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_concepts_from_text("sorry I cannot do that", "beauty", "t").is_err());
    }

    #[test]
    fn reads_openai_and_cohere_answers() {
        let o = serde_json::json!({"choices":[{"message":{"content":"  hello "}}]});
        assert_eq!(openai_text(&o).unwrap(), "hello");
        let empty = serde_json::json!({"choices":[{"message":{"content":null}}]});
        assert!(openai_text(&empty).is_none());
        let c = serde_json::json!({"message":{"content":[{"type":"text","text":"a"},{"type":"text","text":"b"}]}});
        assert_eq!(cohere_text(&c).unwrap(), "ab");
        assert!(cohere_text(&serde_json::json!({"message":{"content":[]}})).is_none());
    }

    #[test]
    fn picks_only_free_text_models_biggest_first() {
        let list = serde_json::json!({"data":[
            {"id":"a/small:free","context_length":8000,"pricing":{"prompt":"0","completion":"0"},"architecture":{"output_modalities":["text"]}},
            {"id":"b/big:free","context_length":128000,"pricing":{"prompt":"0","completion":"0"},"architecture":{"output_modalities":["text"]}},
            {"id":"c/paid","context_length":999999,"pricing":{"prompt":"0.001","completion":"0.002"},"architecture":{"output_modalities":["text"]}},
            {"id":"d/img:free","context_length":99999,"pricing":{"prompt":"0","completion":"0"},"architecture":{"output_modalities":["image"]}},
            {"id":"e/guard:free","context_length":99999,"pricing":{"prompt":"0","completion":"0"},"architecture":{"output_modalities":["text"]}}
        ]});
        assert_eq!(pick_free_models(&list, 3), vec!["b/big:free".to_string(), "a/small:free".to_string()]);
    }

    #[test]
    fn videos_per_shop_is_clamped() {
        assert!(crate::models::videos_per_shop() >= 1 && crate::models::videos_per_shop() <= 6);
    }

    #[test]
    fn every_concept_gets_a_real_distinct_page() {
        let pages = crate::catalog::parse_sitemap("<loc>https://x.app/products/a</loc><loc>https://x.app/plans/b</loc>");
        let mut cs = vec![VideoConcept::new("beauty"), VideoConcept::new("beauty")];
        cs[0].target_path = "/products/made-up".into();
        cs[1].target_path = "/products/a".into();
        fix_targets(&mut cs, &pages);
        assert_eq!(cs[1].target_path, "/products/a");
        assert_eq!(cs[0].target_path, "/plans/b");
        fix_targets(&mut cs, &[]);
        assert!(cs[0].target_path.is_empty());
    }

    const GOOD: &str = r##"{"concepts":[{
        "title": "3 winter skincare mistakes",
        "format": "3 mistakes to avoid",
        "hook": "Your moisturizer isn't the problem",
        "shots": [
          {"voice": "Mistake one is washing your face with hot water every single morning.", "on_screen": "Hot water dries you out", "footage_query": "woman washing face"},
          {"voice": "Mistake two is skipping toner, so your cream has nothing to hold on to.", "on_screen": "Toner first, then cream", "footage_query": "toner cotton pad"},
          {"voice": "Mistake three is using a heavy scrub more than once a week in winter.", "on_screen": "Scrub once a week", "footage_query": "face scrub bathroom"},
          {"voice": "Instead, layer something light and seal it in with a rich night cream.", "on_screen": "Layer, then seal", "footage_query": "night cream jar"}
        ],
        "cta": "The full winter routine is on our site, link in bio.",
        "description": "Dry skin every winter? These three habits might be why. Here is the simple fix.",
        "target_path": "/plans/winter",
        "hashtags": ["#kbeauty", "skincare", "winter skin"],
        "keywords": ["winter skincare"]
    }]}"##;

    #[test]
    fn reads_the_shot_list_and_passes_the_checks() {
        let mut cs = parse_concepts_from_text(GOOD, "beauty", "groq").unwrap();
        assert_eq!(cs[0].shots.len(), 4);
        assert_eq!(cs[0].format, "3 mistakes to avoid");
        assert_eq!(cs[0].shots[1].footage_query, "toner cotton pad");
        check_concept(&mut cs[0]).unwrap();
        // Hashtags cleaned, old fields filled for the current video maker.
        assert_eq!(cs[0].hashtags, vec!["kbeauty", "skincare", "winterskin"]);
        assert_eq!(cs[0].script_lines.len(), 5);
        assert_eq!(cs[0].script_lines[4], cs[0].cta);
        assert_eq!(cs[0].footage_query, "woman washing face");
        assert_eq!(plain("2\u{2011}3\u{00D7} weekly \u{2013} it\u{2019}s fine"), "2-3x weekly - it's fine");
    }

    #[test]
    fn rejects_health_claims_and_thin_scripts() {
        let mut c = parse_concepts_from_text(GOOD, "beauty", "groq").unwrap().remove(0);
        c.description = "This cream will cure dry skin for good.".into();
        let why = check_concept(&mut c).unwrap_err();
        assert!(why.iter().any(|w| w.contains("cure")), "{:?}", why);

        let mut c = parse_concepts_from_text(GOOD, "beauty", "groq").unwrap().remove(0);
        c.shots.truncate(2);
        let why = check_concept(&mut c).unwrap_err();
        assert!(why.iter().any(|w| w.contains("2 shots")), "{:?}", why);

        let mut c = parse_concepts_from_text(GOOD, "beauty", "groq").unwrap().remove(0);
        c.description = "See https://x.app".into();
        assert!(check_concept(&mut c).is_err());

        // "spot treatment" and "a little treat" are fine.
        let mut c = parse_concepts_from_text(GOOD, "beauty", "groq").unwrap().remove(0);
        c.description = "A little treat: our favourite spot treatment routine.".into();
        check_concept(&mut c).unwrap();
    }

    #[test]
    fn recent_hooks_and_patterns_are_not_repeated() {
        let past = vec![
            PastStyle { hook: "Your toner is wasted without this".into(), pattern: "contrarian".into(), format: "routine in steps".into() },
            PastStyle { hook: "Dry skin? Stop doing this.".into(), pattern: "Call-out (who it is for)".into(), format: "3 mistakes to avoid".into() },
        ];
        let mut c = VideoConcept::new("beauty");
        c.hook = "Dry skin? Stop using this".into();
        assert!(repeats_recent(&c, &past).unwrap().contains("opens like"));
        c.hook = "Nobody tells you this about toner".into();
        c.hook_pattern = "call-out".into();
        assert!(repeats_recent(&c, &past).unwrap().contains("last video"));
        c.hook_pattern = "curiosity".into();
        assert!(repeats_recent(&c, &past).is_none());
        // the lead pattern is one not used lately
        let lead = lead_hook_pattern(&past, "2026-12-02T05:00:00Z".parse().unwrap());
        assert!(lead != "call-out" && lead != "contrarian", "{lead}");
        // the lead format skips formats used by the last videos
        let f = lead_format_avoiding("beauty", "2026-12-02T05:00:00Z".parse().unwrap(), &past);
        assert!(f != "routine in steps" && f != "3 mistakes to avoid", "{f}");
        assert!(build_research_prompt(&ALL_SHOPS[0], &[], &[], "", &past).contains("Your toner is wasted"));
    }

    #[test]
    fn old_style_ideas_without_shots_are_dropped() {
        let cs = parse_concepts_from_text(r#"{"concepts":[{"title":"Old","hook":"Hi","script_lines":["a","b"]}]}"#, "beauty", "gemini").unwrap();
        let (good, bad) = keep_good(cs);
        assert!(good.is_empty());
        assert_eq!(bad.len(), 1);
    }
}

/// Ask the providers in PROVIDER_ORDER until one answers. Returns (text, provider).
/// Used by the Instagram/TikTok short-form writer.
#[allow(dead_code)]
pub async fn ask_any(client: &Client, prompt: &str) -> Result<(String, String), String> {
    let mut errors: Vec<String> = Vec::new();
    for provider in PROVIDER_ORDER.iter() {
        match ask_provider(client, provider, prompt).await {
            Ok(text) if !text.trim().is_empty() => return Ok((text, provider.to_lowercase())),
            Ok(_) => errors.push(format!("{}: empty answer", provider.to_lowercase())),
            Err(e) => errors.push(format!("{}: {}", provider.to_lowercase(), e)),
        }
    }
    let joined = errors.join("; ");
    let short: String = joined.chars().take(300).collect();
    Err(format!("no AI provider answered: {short}"))
}
