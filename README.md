# Shop Social Autopilot

A reusable Rust command-line pipeline for planning, rendering, scheduling and publishing short-form product videos. The template separates research, concept generation, rendering, review, scheduling, delivery and reporting.

## Architecture

    Store sitemap / enabled research feeds
       -> concept + per-platform scripts
       -> video rendering (FFmpeg, optional voices/AI images)
       -> review + scheduling records
       -> storage (Hugging Face dataset or Backblaze B2)
       -> posting adapters -> receipts / metrics / digest

The sample shop IDs are **beauty** and **parent**. They are example niches, not existing storefronts or accounts. All example shop domains are reserved and non-routable.

## Quick start

Requirements: Rust stable (edition 2024), Git, FFmpeg/FFprobe on PATH, and Python 3.11 for optional voice and editorial tools. No accounts or credentials are required to build, test or inspect the CLI. With FFmpeg installed, no-voice rendering uses locally generated audio; VOICEOVER=1 enables optional installed voice tools.

    git clone <public-repository-url>
    cd shop-social-autopilot-template
    cargo test --locked
    cargo build --release --locked
    cargo run --locked -- --cli status

On Windows, the batch launcher also supports `sma.bat status`. Build the CLI before using that launcher.

## Configure your own project

1. Copy `secrets.env.example` to `secrets.env` locally. Never commit it. All credential fields are empty.
2. Set `SHOP_BEAUTY_WEBSITE` and/or `SHOP_PARENT_WEBSITE` to your own HTTPS site. Customize `competitors.json`, `hook_bank.json`, and the example category settings in `src/models.rs` for your niche. The sitemap adapter expects `/products/`, `/guides/` or `/plans/` pages.
3. Configure only the integrations you use. Research needs a model provider; rendering uses FFmpeg and optional stock imagery and voices. Cloud storage and publisher adapters need your own accounts. Use licensed or self-produced media.
4. Start with `PUBLISH_MODE=dry`. This prevents social publishing and does not update local or cloud posting receipts. Explicit local PUBLISH_MODE=telegram sends media to your own configured bot for manual posting, rather than posting to social accounts. Research, rendering and scheduling can still call configured services or create data, so use test resources for those.
5. Inspect generated content and queues. Set `PUBLISH_MODE=live` only when intentionally posting to accounts you control.

## Local workflow

| Command (after --cli) | Purpose |
| --- | --- |
| status, slots | Inspect pipeline; slots requires configured storage |
| check-keys | Check configured integrations without publishing |
| research-preview beauty | Inspect a research idea |
| sample-video beauty | Render a sample (with configured media tools) |
| learn | Refresh analytics-informed research |
| fill-slots laptop | Prepare scheduled content with a local runner |
| post-due, post-extras | Deliver due content through configured platforms |
| digest, performance 7 | Status and recent performance |
| store-sync | Synchronize configured stores |

The included make-packs.bat and post-extras.bat files are optional local runner examples. No scheduler is installed. Storage deletion is deliberately not automated. Keep independent backups of media and receipts.

## Cloud automation

The workflow files in .github/workflows are templates. Build/test can run on pushes; image generation, content, digest, and reviewed-video workflows are manual dispatch only and only run in private repositories created from this template. Set repository variable **SMA_ENABLE_AUTOMATION=true** if you want to use them. Opt into actual posting only with **SMA_ENABLE_LIVE_POSTING=true**. Set VOICEOVER=1 as a repository variable if you have configured voice tools. Configure your shop URLs using repository variables and add necessary credentials in GitHub Actions repository secrets. Never paste such values into YAML.

- autopilot.yml: build or reuse CLI, process due jobs, prepare content and update records.
- zimage.yml: optional Kaggle image generation. Replace the placeholder owner/name in kaggle/kernel-metadata.json before enabling this. Use your own notebook and configure its credentials in Kaggle secrets. Notebook outputs are not included.
- digest.yml: reporting using your own Telegram configuration.
- reviewed-youtube.yml: dedicated reviewed beauty-niche YouTube uploader. Configure REVIEWED_YT_OWNER=github only when GitHub is the sole publisher.
- cloud/cron-worker/: optional Cloudflare scheduler to dispatch enabled workflows.
- cloud/dm-relay/: optional authenticated Dailymotion relay. Review its access controls before deploying.

Never activate independent publishers against the same live queue without coordinating ownership and checking receipts. Platform API access is subject to approval, permissions, rate limits, and terms. The template does not create accounts, publish content, or provision external services on its own.

## Reviewed video campaigns

Place your own campaign media under an ignored campaign directory. The review gate requires matching video fingerprints, rights/footage attestations and a review record before the dedicated YouTube queue accepts it. See the validation contract in src/beauty_yt.rs; tools/reviewed_youtube.py creates example editorial briefs and measurement schedules.

This is a source-only template with synthetic examples. There are no private campaign assets, login state, credentials, business dashboards, operational records or previous Git history.
