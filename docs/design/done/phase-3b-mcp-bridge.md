# Phase 3b — Pure-Rust MCP Bridge & `codemode` Namespace Mounting

## Intent

Expose Model Context Protocol (MCP) servers in `gc` with zero turn-0 schema bloat and zero external runtime dependencies:
- Configure `[mcp_servers.<name>]` strictly in user `~/.config/gamecode/config.toml` (stdio or Streamable HTTP).
- Provide `gc mcp list|tools|call|stop` for direct shell/`bash` use, backed by a lazy Unix-socket daemon so stateful stdio MCP servers stay warm across CLI invocations.
- Auto-mount configured MCP servers as first-class `codemode` namespaces (`await api("<server>")` + `await tools.<server>.<tool>(args)`).

## Constraints

- **User-only configuration:** MCP servers come exclusively from `~/.config/gamecode/config.toml`, never from repositories.
- **Zero new crate dependencies:** Built entirely on existing `tokio`, `reqwest`, `serde_json`, `sha2`, and `libc`.
- **Safe server-request posture:** Client requests `tools/list` and `tools/call` only; server-initiated requests (`sampling`, `roots`, `elicitation`) are declined with JSON-RPC `-32601`.
- **No turn-0 schema bloat:** System prompt `<context>` lists only configured MCP server names (1 line); schemas load lazily via `api("<server>")` or `gc mcp tools <server>`.
- **Unix `sun_path` safety:** Daemon socket paths stay under 95 bytes (falling back to `$TMPDIR/gc-mcp-<uid>/` when `GAMECODE_HOME` is deeply nested).

## Structure

### Module / File Boundaries

```text
crates/gamecode-core/src/
  mcp/
    config.rs      # McpServerSpec (Stdio | Http), ${ENV_VAR} expansion, fingerprint & socket path
    transport.rs   # StdioTransport (setsid/killpg, JSON-RPC lines, -32601 decline) & HttpTransport (JSON + SSE + Mcp-Session-Id)
    client.rs      # McpClient (initialize handshake, paginated tools/list, tools/call result normalization)
    daemon.rs      # Lazy Unix-socket daemon (serve_daemon, sock_request, spawn_daemon_if_needed, stop)
    mod.rs         # McpRegistry (in-session lazy cached clients + tool schema cache)
  config.rs        # Paths.mcp_dir; Config.mcp_servers: BTreeMap<String, McpServerSpec>
  context.rs       # 1-line <mcp_servers> list when configured
  codemode/bridge.rs # Auto-mount McpRegistry into api() and tools.<server>.<tool>(args)
  agent/{mod,steps}.rs # Attach McpRegistry to Agent and CodemodeHost
crates/gamecode/src/
  mcp_cmd.rs       # `gc mcp list|tools|call|stop` + hidden `_daemon`
  main.rs          # Wire `gc mcp` subcommand
```

## Checkpoints

1. `just ci` passes completely offline (`fmt-check`, Clippy `-D warnings`, Cargo default lints denied, `cargo-deny`, full test suite, release build).
2. Offline tests (`crates/gamecode-core/tests/mcp_tests.rs`) verify:
   - Stdio MCP handshake, paginated `tools/list`, `tools/call`, `${ENV_VAR}` expansion, server-request `-32601` decline, and `isError` handling.
   - Streamable HTTP MCP transport with both `application/json` and `text/event-stream` responses plus `Mcp-Session-Id`.
   - Persistent Unix-socket daemon preserving stateful stdio server state across independent client calls and stopping cleanly.
   - `codemode` lazy `api("<server>")` discovery and `Promise.allSettled` parallel calls to `tools.<server>.<tool>(args)`, plus `<mcp_servers>` in `Agent` system prompt.
