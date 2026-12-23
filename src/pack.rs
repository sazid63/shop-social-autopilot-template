// =============================================================================
// Job packs: the laptop makes the script + AI pictures (needs the GPU) and puts
// them in B2; GitHub downloads each pack, makes the voice, music and video, and
// uploads the finished video. B2 layout (private bucket):
//   packs/<id>/concept.json   the script (VideoConcept)
//   packs/<id>/plan.json      per shot: stock clip or picture name (ShotVisual)
//   packs/<id>/pic<i>.png     AI pictures
//   videos/<id>.mp4           finished video (written by GitHub)
//   videos/<id>.json          what was made: concept id, shop, title, source
// =============================================================================

use crate::hosting::{b2_get, b2_list, b2_put_bytes, B2};
use crate::models::VideoConcept;
use crate::video::ShotVisual;
use std::collections::BTreeSet;

fn b2() -> Result<B2, String> {
    B2::from_env().ok_or_else(|| "B2 keys missing (B2_KEY_ID, B2_APPLICATION_KEY, B2_BUCKET_NAME, B2_BUCKET_ID)".to_string())
}

/// Ids that have a complete pack (plan.json is uploaded last, so it marks "complete").
pub fn pack_ids(names: &[String]) -> BTreeSet<String> {
    names
        .iter()
        .filter_map(|n| n.strip_prefix("packs/")?.strip_suffix("/plan.json"))
        .map(|s| s.to_string())
        .collect()
}

/// Loop packs (have pending.json): their pictures are drawn on Kaggle and the video is
/// made by `fill-slots github` for its loop time, so `render-packs` must leave them alone.
pub fn slot_pack_ids(names: &[String]) -> BTreeSet<String> {
    names
        .iter()
        .filter_map(|n| n.strip_prefix("packs/")?.strip_suffix("/pending.json"))
        .map(|s| s.to_string())
        .collect()
}

/// Loop packs still waiting for their Kaggle pictures (pending.json but no plan.json yet).
pub fn waiting_ids(names: &[String]) -> BTreeSet<String> {
    let done = pack_ids(names);
    slot_pack_ids(names).into_iter().filter(|id| !done.contains(id)).collect()
}

/// GitHub (zimage): write the picture jobs of every waiting pack to `out` as JSON
/// [{id, pictures:[{name,prompt,seed,width,height}]}]. Prompts only - no keys go to Kaggle.
pub async fn kaggle_jobs(out: &std::path::Path) -> Result<usize, String> {
    let b2 = b2()?;
    let client = crate::runtime::http_client();
    let mut jobs = Vec::new();
    for id in waiting_ids(&b2_list(&client, &b2, "packs/").await?) {
        let pending: serde_json::Value = serde_json::from_slice(&b2_get(&client, &b2, &format!("packs/{}/pending.json", id)).await?)
            .map_err(|e| format!("bad pending.json for {}: {}", id, e))?;
        let pictures = pending.get("pictures").cloned().unwrap_or(serde_json::json!([]));
        if pictures.as_array().map(|a| !a.is_empty()).unwrap_or(false) {
            jobs.push(serde_json::json!({ "id": id, "pictures": pictures }));
        }
    }
    std::fs::write(out, serde_json::to_vec_pretty(&jobs).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    Ok(jobs.len())
}

/// GitHub (zimage): store the pictures Kaggle drew (`dir/<id>/<name>`) in B2 and, when a
/// pack has every picture, write its plan.json last (that marks the pack ready).
/// Packs with missing pictures are left alone; the 15:20 UTC run then uses stock clips.
pub async fn kaggle_store(dir: &std::path::Path) -> Result<Vec<String>, String> {
    let b2 = b2()?;
    let client = crate::runtime::http_client();
    let mut lines = Vec::new();
    for id in waiting_ids(&b2_list(&client, &b2, "packs/").await?) {
        let base = format!("packs/{}", id);
        let pending: serde_json::Value = serde_json::from_slice(&b2_get(&client, &b2, &format!("{}/pending.json", base)).await?)
            .map_err(|e| format!("bad pending.json for {}: {}", id, e))?;
        let names: Vec<String> = pending.get("pictures").and_then(|p| p.as_array()).map(|a| {
            a.iter().filter_map(|p| p.get("name").and_then(|n| n.as_str()).map(|n| n.to_string())).collect()
        }).unwrap_or_default();
        let mut have = 0;
        for name in &names {
            if name.contains('/') || name.contains("..") {
                continue;
            }
            let file = dir.join(&id).join(name);
            match std::fs::read(&file) {
                Ok(bytes) if bytes.len() > 1000 => {
                    b2_put_bytes(&client, &b2, bytes, &format!("{}/{}", base, name), "image/png").await?;
                    have += 1;
                }
                _ => {}
            }
        }
        if have == names.len() && !names.is_empty() {
            let plan = pending.get("plan").cloned().unwrap_or(serde_json::json!([]));
            b2_put_bytes(&client, &b2, serde_json::to_vec_pretty(&plan).map_err(|e| e.to_string())?, &format!("{}/plan.json", base), "application/json").await?;
            lines.push(format!("{}: {} pictures stored, plan.json written", id, have));
        } else {
            lines.push(format!("{}: only {}/{} pictures - left for stock fallback", id, have, names.len()));
        }
    }
    Ok(lines)
}

/// Ids that already have a finished video.
pub fn video_ids(names: &[String]) -> BTreeSet<String> {
    names
        .iter()
        .filter_map(|n| n.strip_prefix("videos/")?.strip_suffix(".mp4"))
        .map(|s| s.to_string())
        .collect()
}

/// Laptop: make a pack for every concept of today that has none yet.
pub async fn make_packs(concepts: &[VideoConcept]) -> Result<Vec<String>, String> {
    let b2 = b2()?;
    let client = crate::runtime::http_client();
    let have = pack_ids(&b2_list(&client, &b2, "packs/").await?);
    let mut made = Vec::new();
    let mut errors = Vec::new();
    for c in concepts {
        if have.contains(&c.id) || c.shots.is_empty() {
            continue;
        }
        let dir = std::env::temp_dir().join(format!("sma-pack-{}", &c.id[..8.min(c.id.len())]));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        crate::logger::info(&format!("pack: making '{}' ({})", c.title, c.shop));
        let r = async {
            let plan = crate::video::plan_visuals(&client, c, &dir).await?;
            let base = format!("packs/{}", c.id);
            b2_put_bytes(&client, &b2, serde_json::to_vec_pretty(c).map_err(|e| e.to_string())?, &format!("{}/concept.json", base), "application/json").await?;
            for v in &plan {
                for (f, kind) in crate::video::shot_files(v) {
                    let bytes = std::fs::read(dir.join(&f)).map_err(|e| e.to_string())?;
                    b2_put_bytes(&client, &b2, bytes, &format!("{}/{}", base, f), kind).await?;
                }
            }
            // Last: marks the pack complete.
            b2_put_bytes(&client, &b2, serde_json::to_vec_pretty(&plan).map_err(|e| e.to_string())?, &format!("{}/plan.json", base), "application/json").await?;
            Ok::<(), String>(())
        }
        .await;
        let _ = std::fs::remove_dir_all(&dir);
        match r {
            Ok(()) => made.push(c.title.clone()),
            Err(e) => {
                crate::logger::error(&format!("pack: failed for '{}': {}", c.title, e));
                errors.push(e);
            }
        }
    }
    crate::comfy::stop();
    if made.is_empty() && !errors.is_empty() {
        return Err(errors.join("; "));
    }
    Ok(made)
}

/// How many complete packs still have no video (cheap: one B2 listing).
pub async fn pending_count() -> Result<usize, String> {
    let b2 = b2()?;
    let client = crate::runtime::http_client();
    let names = b2_list(&client, &b2, "").await?;
    let done = video_ids(&names);
    let slot = slot_pack_ids(&names);
    Ok(pack_ids(&names).into_iter().filter(|id| !done.contains(id) && !slot.contains(id)).count())
}

/// GitHub: render every complete pack that has no video yet. `limit` caps one run.
pub async fn render_packs(limit: usize) -> Result<Vec<String>, String> {
    let b2 = b2()?;
    let client = crate::runtime::http_client();
    let names = b2_list(&client, &b2, "").await?;
    let done = video_ids(&names);
    let slot = slot_pack_ids(&names);
    let todo: Vec<String> = pack_ids(&names).into_iter().filter(|id| !done.contains(id) && !slot.contains(id)).take(limit).collect();
    let mut made = Vec::new();
    let mut errors = Vec::new();
    for id in todo {
        let dir = std::env::temp_dir().join(format!("sma-render-{}", &id[..8.min(id.len())]));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let r = async {
            let base = format!("packs/{}", id);
            let concept: VideoConcept = serde_json::from_slice(&b2_get(&client, &b2, &format!("{}/concept.json", base)).await?)
                .map_err(|e| format!("bad concept.json: {}", e))?;
            let plan: Vec<ShotVisual> = serde_json::from_slice(&b2_get(&client, &b2, &format!("{}/plan.json", base)).await?)
                .map_err(|e| format!("bad plan.json: {}", e))?;
            for v in &plan {
                for (f, _) in crate::video::shot_files(v) {
                    let bytes = b2_get(&client, &b2, &format!("{}/{}", base, f)).await?;
                    std::fs::write(dir.join(&f), bytes).map_err(|e| e.to_string())?;
                }
            }
            crate::logger::info(&format!("render: '{}' ({})", concept.title, concept.shop));
            let (source, path) = crate::video::make_video(&client, &concept, Some((&plan, &dir))).await?;
            let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
            let info = serde_json::json!({
                "concept_id": concept.id, "shop": concept.shop, "title": concept.title,
                "source": source.name(), "made_at": chrono::Utc::now().to_rfc3339(),
            });
            b2_put_bytes(&client, &b2, info.to_string().into_bytes(), &format!("videos/{}.json", id), "application/json").await?;
            // Last: the mp4 marks the video done.
            b2_put_bytes(&client, &b2, bytes, &format!("videos/{}.mp4", id), "video/mp4").await?;
            // Same Instagram/TikTok rules as fill-slots: own versions, shared video as fallback.
            let mut concept = concept;
            crate::slots::add_short_versions(&client, &b2, &mut concept, &id, chrono::Utc::now().date_naive()).await;
            let n = crate::cloud_post::schedule_video(&client, &b2, &concept, &id).await?;
            crate::logger::info(&format!("render: scheduled {} post(s) for '{}'", n, concept.title));
            Ok::<String, String>(concept.title)
        }
        .await;
        let _ = std::fs::remove_dir_all(&dir);
        match r {
            Ok(t) => made.push(t),
            Err(e) => {
                crate::logger::error(&format!("render: failed for pack {}: {}", id, e));
                errors.push(format!("{}: {}", id, e));
            }
        }
    }
    if !errors.is_empty() {
        return Err(format!("made {}, failed {}: {}", made.len(), errors.len(), errors.join("; ")));
    }
    Ok(made)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_complete_packs_and_done_videos() {
        let names: Vec<String> = [
            "packs/a/concept.json", "packs/a/plan.json", "packs/a/pic0.png",
            "packs/b/concept.json", // no plan yet: not complete
            "videos/a.mp4", "videos/a.json", "packs/c/plan.json",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(pack_ids(&names).into_iter().collect::<Vec<_>>(), vec!["a", "c"]);
        assert_eq!(video_ids(&names).into_iter().collect::<Vec<_>>(), vec!["a"]);
        let w: Vec<String> = ["packs/k/pending.json", "packs/k/plan.json", "packs/w/pending.json", "packs/w/concept.json", "packs/z/plan.json"]
            .iter().map(|s| s.to_string()).collect();
        assert_eq!(waiting_ids(&w).into_iter().collect::<Vec<_>>(), vec!["w".to_string()]);
        let more: Vec<String> = ["packs/k/pending.json", "packs/k/plan.json"].iter().map(|s| s.to_string()).collect();
        assert_eq!(slot_pack_ids(&more).into_iter().collect::<Vec<_>>(), vec!["k"]);
    }
}
