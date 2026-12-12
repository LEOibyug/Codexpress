`codex-models-0.177.3.json` is the unmodified model catalog from OpenAI Codex
tag `rust-v0.177.3`, `codex-rs/models-manager/models.json`;
`codex-prompt-0.177.3.md` is its fallback `codex-rs/models-manager/prompt.md`:
https://github.com/openai/codex/blob/rust-v0.177.3/codex-rs/models-manager/models.json

Licensed under Apache-2.0; the upstream license and notice are included here
and in the application bundle. The gateway merges this offline catalog with provider
metadata for model listings. Explicit Codex sync also uses it as a fallback
when no custom catalog or cache exists. Local overrides and saved policies
take precedence. Generated catalogs are static until the next sync.
