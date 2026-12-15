# Public pricing research (web subagents, pages fetched 2026-12-12)

Provenance: a web-research subagent of the evaluator session fetched the pages below and quoted figures; a second fetch agent re-read four pages. The evaluator did not open the pages itself. "2nd: yes" = the sentence was quoted again by the second fetch; "2nd: no" = the second fetch got only the page title. Treat every figure as a tariff quote to re-verify at reservation time and to reconcile against a real charge. Vertex AI is shown by Google as "Gemini platform" (formerly "Gemini Enterprise Agent Platform, Vertex AI").

## Sources
P1 https://cloud.google.com/vertex-ai/generative-ai/pricing (redirects to https://cloud.google.com/model-garden/pricing) · P2 https://aistudio.google.com/docs/pricing · E1 https://docs.cloud.google.com/gemini/platform/models/embeddings/get-text-embeddings · E3 https://docs.cloud.google.com/gemini/platform/models/embeddings/batch-prediction-genai-embeddings · B1 https://docs.cloud.google.com/gemini/platform/models/consumption-options/batch-inference · C1 https://docs.cloud.google.com/gemini/platform/models/capabilities/context-caching · V1 https://docs.cloud.google.com/gemini/platform/models/capabilities/video-understanding · V2 .../capabilities/audio-understanding · S1 https://cloud.google.com/sql/pricing · S2 https://cloud.google.com/sql/sla · S3 https://docs.cloud.google.com/sql/docs/postgres/extensions · K2 https://developers.google.com/profile/help/benefits · K6 https://blog.google/innovation-and-ai/technology/developers-tools/google-cloud-credits-gdp-ai-studio/ · K7 https://cloud.google.com/skus/exclusions · F1 https://docs.cloud.google.com/free/docs/free-cloud-features · G1 https://gemma.ai/models/embeddinggemma/

## 1. Embeddings (P1, P2, E1, E3)
- gemini-embedding-001: USD 0.15 per 1M input tokens online; batch on the Vertex list USD 0.12 (20% off); on the Gemini Developer API batch USD 0.075 (50% off). Which SKU a Vertex batch job bills is not confirmed.
- gemini-embedding-2 text: USD 0.20 online, 0.10 batch; other modalities per 1M online/batch: image 0.45/0.225, audio 6.50/3.25, video 12.00/6.00.
- Batch for embeddings: supported (Preview) for gemini-embedding-001 and gemini-embedding-2; 1,000,000 rows and 1 GB a job, JSONL in Cloud Storage; "can remain queued for up to 72 hours, with a target turnaround time of under 24 hours".
- gemini-embedding-001: 2,048 tokens a text (excess silently truncated), 250 texts and 20,000 tokens a request; output up to 3072 dimensions, 768/1536/3072 recommended; below 3072 the caller normalises. Korean is in the supported language list.

## 2. Generative models, USD per 1M tokens, global endpoint (P1, B1, C1)
| Model | Standard in / out | Batch in / out | Cached in, standard / batch |
| --- | --- | --- | --- |
| Gemini 3.8 Flash through 2026-12-31 (promotion) | 0.75 / 3.75 | 0.375 / 1.875 | 0.075 / 0.0375 |
| Gemini 3.8 Flash from 2027-01-01 | 1.50 / 7.50 | 0.75 / 3.75 | 0.15 / 0.075 |
| Gemini 3.5 Flash | 1.50 / 9.00 | 0.75 / 4.50 | 0.15 / 0.075 |
| Gemini 3.5 Flash-Lite | 0.30 / 2.50 | 0.15 / 1.25 | 0.03 / 0.015 |
| Gemini 3.1 Flash-Lite | 0.25 / 1.50 | 0.125 / 0.75 | 0.025 / 0.0125 |
| Gemini 2.5 Flash-Lite | 0.10 / 0.40 | 0.05 / 0.20 | 0.01 / not listed |
| Gemini 4 Hydrogen | 1.50 / 7.50 | 0.75 / 3.75 | 0.075 / 0.0375 |
- Non-global endpoints cost 10% more for Gemini 3 and later.
- Batch: "offered at a 50% discounted rate compared to real-time inference"; queue up to 72 hours; most jobs complete within 24 hours of starting; not a Covered Service of any SLA; up to 200,000 requests and 1 GB a job.
- Caching in batch: implicit caching on by default for Gemini 2.5 and later; for Gemini 3 and later "the cache and batch discounts stack, providing a 95% total discount on cached input tokens"; explicit caching is not supported in batch.

## 3. Media tokens (V1, V2)
- Video, Gemini 3 and 4: 70 tokens a frame at 1 FPS (default, low, medium), 280 at high; 5 text tokens per timestamp. Audio: 25 tokens a second (the AI Studio pages say 32). About 100 tokens a second of video with audio at default resolution. Maximum about 45 minutes with audio for the Flash classes.
- A 30-minute video is about 180,000 input tokens: USD 0.027 at 3.5 Flash-Lite batch, 0.135 at 3.8 Flash batch from January, output extra.

## 4. Cloud SQL for PostgreSQL, Enterprise edition (S1, S2, S3) — 2nd: no
| Item | us-central1 | asia-northeast3 |
| --- | --- | --- |
| db-f1-micro (shared, 0.6 GiB) a month | 7.665 | 10.001 |
| db-g1-small (shared, 1.7 GiB) a month | 25.55 | 33.215 |
| vCPU a month / memory per GiB-month | 30.149 / 5.11 | 39.201 / 6.643 |
| 1 vCPU + 3.75 GiB (computed) | 49.31 | 64.11 |
| SSD per GiB-month / backups per GiB-month | 0.17 / 0.08 | 0.221 / 0.104 |
- "Shared CPU machine types (db-f1-micro and db-g1-small) are not covered by the Cloud SQL SLA". HA doubles compute and storage. Internet egress USD 0.19 per GiB. Idle IPv4 USD 0.01 an hour.
- pgvector: "PostgreSQL versions 13 and later support version 0.8.5"; HNSW documented; no Google page gives the HNSW dimension limit (upstream: vector 2,000, halfvec 4,000). The Seoul figures come from the page's embedded data, not a rendered table.

## 5. Credits (K2, K6, K7, F1)
- Developer program through Google One AI plans — 2nd: yes: "Google AI Ultra 5x: $40 USD per month in GenAI and Google Cloud developer credits" (Pro USD 10, Ultra 20x USD 100); "Monthly Google Cloud credits expire one year after the date they are granted."; eligible: "Google Cloud and Google Maps Platform products, including the Gemini API, Google AI Studio, Firebase, Gemini Enterprise Agent Platform, and the Google Maps API."; exclusions by reference to the Discount Exclusions page.
- Discount Exclusions (K7) — 2nd: no: the first agent reports the list names "Generative AI" among excluded categories, which is not reconciled with the sentence above.
- Free Trial — 2nd: yes: "The $300 credit can't pay for Gemini platform (formerly known as Gemini Enterprise Agent Platform, Vertex AI) services if you sign up for a free trial or upgrade to a paid account on or after November 16, 2026."; "preloaded with $300 in free Welcome credit which is valid for 90 days"; it also cannot pay for the Gemini API in AI Studio or partner models. Cloud SQL is not in the exclusion list.
- No page states a batch-specific credit rule.

## 6. Open local embedding models (G1)
- EmbeddingGemma: 308M parameters, 768 dimensions (truncatable), 2K tokens, Gemma Terms of Use, "works without internet connection", "over 100 languages" (Korean not named). EmbeddingGemma 2: 740M total, 8,192 tokens, Apache 2.0. Not used in this evaluation (E9 used intfloat/multilingual-e5-small, which needs no licence acceptance).

## Not verified from an official page
Seoul Cloud SQL prices in the console; whether an in-use public IPv4 is charged; HNSW limits and halfvec on Cloud SQL; the embedding batch SKU on Vertex (20% or 50%); audio 25 or 32 tokens a second; whether developer credits cover Vertex batch given K7; whether a free trial begun before 2026-11-16 covers Vertex; how the 3.8 Flash promotion is billed for batch.
