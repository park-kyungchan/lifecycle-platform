# The Vertex batch runner: location, model names and request paths

Purpose: `scripts/ap-batch-vertex` submits a Gemini generative model on the location where it answers without a flag, keeps the embedding model where it lives, knows the short names of the models in use, and refuses a request file under an Academy or personal-data path before any upload.

## Requirements

- R1: `submit` takes its location from the first that applies: `--location`; the environment variable `VERTEX_BATCH_LOCATION` when set and not empty; `global` for a generative model (every model but an embedding one); `us-central1` for an embedding model, a `publishers/` name being an embedding one when it holds `embedding`. The dry run's member `location` names the location used and its `payload.model` is unchanged.
- R2: `status` and `collect` read the location from a full job resource name (`projects/<p>/locations/<l>/batchPredictionJobs/<id>`) when given one; otherwise `--location`, else `VERTEX_BATCH_LOCATION`, else they read the job on `global` and, when it is not found there (HTTP 404), on `us-central1`.
- R3: The short model names are `gemini-3-flash-preview`, `gemini-embedding-001`, `gemini-4-neon` and `gemini-4-carbon`, each the model `publishers/google/models/<name>`; a name beginning `publishers/` passes as given, `--help` lists the four short names, and any other name is refused `unsupported_model` with exit status 2.
- R4: A `--requests` path that is, or resolves to, a path under a directory whose name begins `edu-`, `education-` or `academy-`, or that holds a component `consultations`, `students` or `student-records`, or `evals/lesson`, is refused `academy_path` with exit status 2 before any token is read or any network call, also in a dry run.
