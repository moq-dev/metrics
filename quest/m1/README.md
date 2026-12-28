# m1: Tier 1 live streaming engine, cardinality bounds, and query AST

## Goal

Build the proven in-memory Tier 1 streaming core: bounded per-series hot rings with automatic per-prefix overflow rollup (`metrics_ring`), the canonical query AST and parser (`metrics_query`), and O(1) incremental materialized views (`metrics_live`) that drive sub-second live MoQ tracks without polling or rescanning.

## Required

- [m0](/quest/m0/README.md) - depends on `metrics_wire` and `metrics_sketch`
