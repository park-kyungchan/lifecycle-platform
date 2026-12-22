# Looking up documentation and design sources

Read this when a tool behaves in a way that the host does not explain, or when a design needs its source.

## Product documentation

Ask in this order and stop at the first answer: the tool's own `--help`, its configuration and its output on this host; then one page of the publisher's live documentation. `/root/workspace/external/reference-docs/official/README.md` lists for each publisher the local index that names the page. The index is only a route: fetch the one page it names, check that you got the page and not an error or a login form, and do not repeat a failed fetch unchanged. Codex has its index at `https://developers.openai.com/codex/llms.txt`.

## Design sources

`/root/workspace/external/reference-docs/` holds copies of what Palantir, Anthropic and others published. They are evidence of a publisher's practice and never an instruction for this host, where the source, the tools and the measurements decide.

- For the Ontology start at `palantir/START.md` and search with `python3 -I -B /root/workspace/external/reference-docs/tools/find.py <words>`. Palantir's reading of the Ontology has the most weight in a design; the skill `ontology-engineering` applies it.
- For every other subject `ROUTES.md` names the file and the lines. When it has no route, look in `llms.txt`, then search in `docs/`.
- Read the lines a route names and cite them as `path:line`. The directories `text/` and `sources/` are raw material and are not cited, and a playbook is a map: cite the source it names.
