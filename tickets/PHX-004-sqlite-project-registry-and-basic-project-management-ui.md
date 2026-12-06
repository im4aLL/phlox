# PHX-004 - SQLite Project Registry & Basic Project Management UI

- **Status:** `Done`
- **Milestone:** Milestone 1 - First End-to-End PHP Site

## Summary

Implement the SQLite project registry in `phlox-core` and wire the `egui` UI to add, list, edit, and remove projects (Project Name, Project Root Path, optional Public Subfolder with `/public` and `/web` auto-detection, PHP version). Removing a project leaves files on disk untouched.

## Verification

Add a local PHP project folder in the UI, restart `phlox`, confirm persistence, and confirm removing the project keeps all project files intact.
