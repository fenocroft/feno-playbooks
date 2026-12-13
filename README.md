# FenoCroft Official Routine Playbooks (`feno-playbooks`)

Official dormant parameterized routine blueprints (`playbook.md.tmpl`) and deterministic blueprint registry for [FenoCroft](https://fenocroft.dev/playbooks/).

## Install

With [feno-agent v0.2.0](https://github.com/fenocroft/feno-agent/releases/tag/v0.2.0),
browse the catalog and explicitly instantiate a blueprint. Replace
`core-maintainer` with an agent ID from your `fenod.toml`:

```sh
feno routine catalog
feno routine template-info pr-security-review
feno routine install pr-security-review --agent core-maintainer \
  --set repository=fenocroft/feno-agent --paused
```

The CLI checks downloaded archives against the catalog's SHA-256 digests.
`--paused` writes a disabled routine; browsing the catalog creates no routines.
For offline use, copy this checkout to the target machine and pass
`./playbooks/official/pr-security-review/playbook.md.tmpl` in place of the slug.

## Write and test a custom blueprint

Save this as `./readme-check/playbook.md.tmpl`:

```toml
+++
[blueprint]
slug = "readme-check"
name = "README check"
version = "0.1.0"
category = "quality"
description = "Review a documentation file and summarize missing setup steps."
author = "Your Name"
license = "MIT"

[blueprint.vars.doc_path]
type = "string"
description = "Documentation path relative to the agent workspace."
default = "README.md"

id = "[[ instance_id ]]"
name = "Check [[ doc_path ]]"
agent_id = "[[ agent_id ]]"
enabled = [[ enabled ]]
mode = "readonly"

[[triggers]]
kind = "interval"
every_ms = 3600000
+++

Read `[[ doc_path ]]` in the workspace. Summarize any missing setup steps
without editing files.
```

Use `[[ variable ]]` for values bound at install time. The CLI supplies
`instance_id`, `agent_id`, and `enabled`. Runtime placeholders such as
`{{ event.data.title }}` are left for `fenod` to render when it receives an
event with that field.

Preview the generated Markdown first. The dry run needs no daemon and writes
no routine file:

```sh
feno routine install ./readme-check/playbook.md.tmpl --id readme-check-test \
  --agent core-maintainer --set doc_path=CONTRIBUTING.md --paused --dry-run
```

Check that the rendered prompt names `CONTRIBUTING.md` and the frontmatter has
`enabled = false`. To test runtime rendering, install the paused instance and
use a running daemon that loads the same config:

```sh
feno routine install ./readme-check/playbook.md.tmpl --id readme-check-test \
  --agent core-maintainer --set doc_path=CONTRIBUTING.md --paused
feno routine inspect readme-check-test
feno routine fire readme-check-test --dry-run
```

The second dry run renders the prompt without spawning a run. For event-driven
blueprints, add `--event-json ./sample-event.json` to test with a fixture.
The installed file is `~/.config/feno/routines/readme-check-test.md` by default
on Linux (or under `daemon.routines_dir` if configured).

## Validation & Deterministic Build

The builder uses the released routine parser and renderer. Clone feno-agent
v0.3.0 beside this checkout, if it isn't already there:

```sh
git clone --depth 1 --branch v0.3.0 https://github.com/fenocroft/feno-agent.git ../feno-agent
```

The builder checks official blueprints against the [schema](schema/blueprint.schema.json)
and exercises their variable combinations and rendered routines.

```sh
cargo test --locked --workspace
cargo run --locked -p playbooks-builder -- validate
PLAYBOOKS_GENERATED_AT=2026-12-12T00:00:00Z cargo run --locked -p playbooks-builder -- build
```

The site signs the published [index](https://fenocroft.dev/playbooks/v1/index.json)
with a [detached signature](https://fenocroft.dev/playbooks/v1/index.json.asc).
Tagged GitHub releases include `index.json`, the `.tar.zst` blueprint archives,
and `SHA256SUMS` for those assets.
