"""Offline editorial and measurement planner for Beauty YouTube only."""
import argparse
import json
from datetime import date, datetime, timedelta, timezone

# Alternate two rounds of the same three formats. Every episode answers a new
# question; we do not reupload the same asset or fabricate a hands-on result.
BRIEFS = (
    ("pack-count", "Example Mask: single mask vs 4-pack cost per mask",
     "Show both actual packs and a dated price source side by side.",
     "Show the arithmetic and answer with the checked price per mask.",
     "Use the same seller, currency, region and date; say if shipping is excluded."),
    ("texture-test", "Example Essence: what does one pump look like?",
     "Show the named bottle and one real pump in a tight shot.",
     "Show the amount and texture; finish with a useful observation.",
     "Do not imply that one pump is the recommended dose unless the label says so."),
    ("side-by-side", "Product A vs Product B: how do the finishes differ?",
     "Show two labeled swatches on the same skin, in the same light.",
     "Show the dry-down side by side and describe the visible finishes.",
     "Use both exact variants; do not infer SPF, protection or results on other skin tones."),
    ("pack-count", "Example Mask: what is actually in the box?",
     "Put the sealed box and readable pack count in frame immediately.",
     "Open the real pack and count the individually wrapped masks on camera.",
     "Use the named SKU and market; do not generalize across versions."),
    ("texture-test", "Example spray serum: what does the mist look like?",
     "Show the labeled bottle and a real spray against a contrasting background.",
     "Show the observed spray pattern and finish under consistent lighting.",
     "Film safely and follow label instructions; do not claim treatment or hydration results."),
    ("side-by-side", "Example Essence Essence vs Example Cream: texture comparison",
     "Show both labeled formulas together and cut to matched close-ups.",
     "Show the two textures and describe what is visible, not which is better for everyone.",
     "Match light, skin and filming angle; identify the full product names."),
)
METRICS = ("shown_in_shorts_feed", "stayed_to_watch_percent", "engaged_views",
           "average_percent_viewed", "average_view_seconds", "subscribers_gained",
           "shorts_feed_share_percent", "search_share_percent",
           "youtube_attributed_site_visits")

def brief(n):
    if n < 1:
        raise ValueError("episode starts at 1")
    fmt, title, shot, answer, qualification = BRIEFS[(n - 1) % len(BRIEFS)]
    return {
        "episode": n, "series": "See the Difference", "format": fmt,
        "working_title": title, "length_target_seconds": [18, 28],
        "opening_0_1s": shot, "middle_and_payoff": answer,
        "claim_check": qualification,
        "cover": "Pick a sharp frame from the demo, not the end card; make product labels readable.",
        "ending": "Give the answer before any optional channel-profile CTA; no logo intro or link wall.",
        "description": "Name the exact product, state what was observed, and disclose affiliate links.",
        "footage_rule": "Film a fresh take of the exact product for each episode. No stock visuals, recycled source clips, or card-only hooks.",
        "coverage": ["0-1s: readable product or comparison", "middle: close-up of the action or matched comparison", "end: visible answer before CTA"],
        "review": "Watch the edit against the original files; record stable source IDs, rights, and footage hashes. Check captions and the opening frame.",
    }

def checkpoints(published):
    start = datetime.fromisoformat(published.replace("Z", "+00:00"))
    if start.utcoffset() is None:
        raise ValueError("include time zone, e.g. +00:00")
    start = start.astimezone(timezone.utc)
    return {str(hours)+"h": (start + timedelta(hours=hours)).isoformat() for hours in (48, 168)}

def plan(start):
    return [dict(brief(n), target_date=(start + timedelta(days=offset)).isoformat())
            for n, offset in enumerate((0, 2, 4, 7, 9, 11), 1)]

def scorecard(published):
    return {window: {"capture_at": at, **dict.fromkeys(METRICS)}
            for window, at in checkpoints(published).items()}

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("episode", nargs="?", type=int)
    parser.add_argument("--plan-start", type=date.fromisoformat,
                        help="date for a six-episode, two-week plan (YYYY-MM-DD)")
    parser.add_argument("--published", help="actual YouTube publication timestamp with timezone")
    args = parser.parse_args()
    if args.plan_start and (args.episode is not None or args.published):
        parser.error("--plan-start is a separate mode")
    if not args.plan_start and args.episode is None:
        parser.error("provide an episode or --plan-start")
    try:
        if args.plan_start:
            result = {
                "episode_plan": plan(args.plan_start),
                "measurement": "Compare at 48h and 168h, by format and similar length; null is not zero.",
                "baseline": None,
                "baseline_note": "Record your own pre-trial channel metrics. No default numeric baseline is assumed.",
            }
        else:
            result = brief(args.episode)
            if args.published:
                result["studio_review_at"] = checkpoints(args.published)
                result["studio_scorecard"] = scorecard(args.published)
    except ValueError as exc:
        parser.error(str(exc))
    print(json.dumps(result, indent=2))

if __name__ == "__main__":
    main()
