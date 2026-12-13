# FenoCroft Official Routine Playbooks (`feno-playbooks`)

Official dormant parameterized routine blueprints (`playbook.md.tmpl`) and deterministic blueprint registry for [FenoCroft](https://fenocroft.dev/playbooks/).

## Install

Install all 12 dormant templates offline into `/usr/share/feno/playbooks/` (zero background timers are auto-started):

```sh
sudo apt install feno-playbooks   # Debian / Ubuntu
sudo dnf install feno-playbooks   # Fedora / Rocky Linux
```

Instantiate a routine explicitly with `feno routine install`:

```sh
feno routine catalog
feno routine install pr-security-review --agent core-maintainer --set repository=fenocroft/feno-agent
```

## Validation & Deterministic Build

```sh
cargo test --workspace
cargo run -p playbooks-builder -- validate
cargo run -p playbooks-builder -- build
```
