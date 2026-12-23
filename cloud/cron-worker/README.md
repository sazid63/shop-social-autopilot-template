# Optional Cloudflare scheduler
This worker can dispatch the manually enabled GitHub workflows at the times in wrangler.toml.
Configure your own GitHub repository, narrowly scoped Actions token, and unique cron secret using encrypted Worker secrets or the Cloudflare dashboard.
Inspect worker.js for environment variable names. The control routes require the cron secret and the GitHub webhook requires its own HMAC secret.
Deploy only after setting up your repository and confirming its workflow settings. No Worker is deployed by this template.
