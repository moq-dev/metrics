# [S] Decide whether relays may read server metrics

## Goal

Set the read policy for `PrincipalRole::Relay` on `.self` for both native and Prometheus queries. Tenant reads stay confined and system access stays unchanged. Keep the existing relay regression tests until the maintainer picks the policy.

## Waiting

- Maintainer: should relays keep reading .self?
  - Exclude it (recommended by the plan). Reject relay grants rooted at `.self` or a descendant, omit that partition from unrestricted reads and metadata, and return 403 for explicit selectors on either API. This aligns reads with the system-only health and write policy. Document the upgrade and that an invalid live reload leaves the prior credentials active.
  - Keep it. Preserve scoped and unrestricted relay reads, including metadata. Document the deliberate difference from health and write permissions and retain the existing regression tests.

## Plan

Apply the chosen policy to the shared [read authority](/rattle/metrics_server_core/src/auth.rt) and [role checks](/rattle/metrics_core/src/scope.rt). Cover both routes over TLS with actual server metrics present, including explicit and unrestricted queries. Regenerate and publish any affected MIR and run `just ci`.

## Hosts

- linux - Rattle proving, Landlock confinement and native TLS tests require Linux
- x86_64 - native server executable backend
