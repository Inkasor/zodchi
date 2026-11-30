---
name: workspace-audit
description: Inventory a named directory and prepare verified archive copies with Zodchi Flow. Use when the user asks to audit files, caches, or Git checkouts.
---

# Workspace audit

Use `zodchi flow workspace-audit --help` for the CLI and the [workspace audit guide](https://github.com/Inkasor/zodchi/blob/main/docs/workspace-audit.md) for the arguments and archive decision format.

Start with `zodchi flow workspace-audit --args "<args-file>" --detach`. Use `zodchi flow status <run-id>` to review the inventory and follow the reported owner decision and resume instructions. The workflow inventories the directory and can create a verified archive copy of approved files. It preserves the originals.
