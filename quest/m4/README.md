# m4: SDKs (Rust + browser WASM), moq-stats replacement, and PromQL/alerting compatibility

## Goal

Deliver the end-user and operator surfaces that let applications, browsers, `moq-relay`, and infrastructure deployments adopt `moq-dev/metrics` directly — retiring `moq-stats`, custom dashboard aggregators, and VictoriaMetrics/Grafana stacks.

## Required

- [m3](/quest/m3/README.md) - depends on MoQ transport and the native server
