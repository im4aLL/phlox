# PHX-009 - Editable Domains, Custom TLD `/etc/hosts` Fallback & Conflict Detection

- **Status:** `Todo`
- **Milestone:** Milestone 2 - Domains, Wildcard DNS & HTTPS

## Summary

Support custom project domains (e.g., `api.myapp.test`), `/etc/hosts` fallback with explicit elevation prompts for non-`.test` TLDs, duplicate domain prevention, and clear UI error reporting when ports `80`, `443`, or `2019` are already occupied by host services.

## Verification

Edit a project's domain and verify routing updates with zero downtime; occupy port `80` or `2019` with a dummy listener and confirm Phlox reports an actionable conflict error.
