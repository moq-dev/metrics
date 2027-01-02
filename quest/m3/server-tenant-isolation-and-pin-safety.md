# [S] Exclude .self from relay reads

## Goal

Exclude `.self` (and its descendants) from `PrincipalRole::Relay` reads across both native and Prometheus query APIs so relay read authority aligns with the system-only health and write policy. Tenant reads stay confined and `PrincipalRole::System` access stays unchanged.

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-back`):
- ✅ **Exclude `.self` from `PrincipalRole::Relay` reads:** Reject relay grants rooted at `.self` or a descendant, omit the `.self` partition from unrestricted relay reads and metadata, return `403` for explicit `.self` selectors on both native and Prometheus APIs, and document the upgrade alongside the guarantee that an invalid live reload leaves prior credentials active (rejected: keeping scoped and unrestricted relay reads on `.self` and documenting the discrepancy with health and write permissions).

Apply this policy to the shared [read authority](/rattle/metrics_server_core/src/auth.rt) and [role checks](/rattle/metrics_core/src/scope.rt). Cover both routes over TLS with actual server metrics present, including explicit and unrestricted queries, replacing the prior relay-reads-`.self` regression tests with exclusion coverage. Regenerate and publish any affected MIR and run `just ci`.

## Hosts

- linux - Rattle proving, Landlock confinement and native TLS tests require Linux
- x86_64 - native server executable backend
