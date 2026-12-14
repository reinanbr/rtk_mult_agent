# Phase 2: API proxy

Status: **P1, P2 and P5 implemented** (`crates/rma-proxy`, binary `rma-proxy`, managed with
`rma proxy start|stop|status|env`, read with `rma gain --usage`). P3 and P4 remain design.
P2 and P5 are off by default. See §8 for what was verified.
Written from scratch; RTK's own proxy (`rtk-proxy`, `rtk llm-proxy`) is BUSL-1.1 and is
neither used nor consulted beyond its documented behaviour (see
[VERIFIED_ASSUMPTIONS.md §5](VERIFIED_ASSUMPTIONS.md)).

## 1. Why a proxy at all

Hooks see tool calls, not the model's traffic. That leaves three gaps:

| Gap | Hooks today | With a proxy |
|---|---|---|
| Real token usage per agent | estimates (bytes / 4); subagent transcripts carry `usage` (M5 finding, undocumented format) | exact `usage` from every response |
| Context already in the conversation | same-agent pointers for Bash/Read only | dedup of any repeated large block (tool results, files) across turns |
| Cross-agent repetition | cache saves time, not tokens | still mostly unavoidable (each agent's context is its own); the proxy can only measure it |

A proxy is the only place that sees **input** tokens. It is also the riskiest component:
it sits in front of every request, handles credentials, and a bug corrupts conversations.
Hence: opt-in, measured-first, conservative.

## 2. Scope by stage

1. **P1, observe only.** Forward bytes unchanged, record `usage` (input, cache creation,
   cache read, output) per request and attribute it to session/agent (see §4). This gives
   `gain` real numbers. No transformation.
2. **P2, cache-stable transforms only.** Allowed transforms must preserve the prompt
   cache: never edit content that precedes a cache breakpoint already sent; only shorten
   the **newest** tool result(s) in a request, the same way on every retry. Candidates:
   replace a tool result identical to one already present earlier in the same conversation
   with a reference (`[same output as tool result #n above]`). Rule: if the transform can't
   be proven byte-stable across retries, don't do it.
3. **P3 (maybe), cross-agent hints.** Inject nothing by default. Any injection costs tokens
   and breaks caching; only with measured net savings.

4. **P4 (opt-in), shared prompt prefixes.** Parallel agents whose requests differ only in
   small, volatile parts of the system prompt (dates, cwd, session ids) miss each other's
   prompt cache. Normalizing those parts into a stable form lets them share the cached
   prefix. Only for fields we can identify exactly; the replaced value is moved after the
   last cache breakpoint so the model still sees it. Measured before enabling (P2's rule).
5. **P5 (opt-in), model routing by agent role.** A per-role table (e.g. `Explore` →
   a cheaper model) applied to requests attributed to that role (§4). Off by default:
   it changes behaviour and quality, so it needs an explicit user decision per role, a
   visible marker in the ledger, and benchmark numbers on correctness as well as cost.

Explicitly out of scope: rewriting model outputs, summarizing history (that is the
client's compaction), changing parameters other than the model in P5.

## 3. Architecture

```
Claude Code ──HTTP──▶ rma-proxy (127.0.0.1:<port>, per user) ──HTTPS──▶ upstream
                          │  usage, ids
                          ▼
                        rmad (ledger)
```

- Separate binary `rma-proxy`, own crate, Apache-2.0, hyper + rustls. Streaming (SSE)
  passed through chunk by chunk; `usage` parsed from `message_start` / `message_delta`.
- Upstream = the value `ANTHROPIC_BASE_URL` had before us (or the default API). Auth
  headers are forwarded untouched, never logged, never stored.
- Fail-open is **not** possible for a proxy the client points at: if the proxy is down,
  requests fail. So: the proxy is started and health-checked by `rma doctor`/SessionStart,
  and `rma proxy disable` restores the previous `ANTHROPIC_BASE_URL` in one step.
- Timeouts and body limits identical to upstream behaviour; no buffering of full streams.

## 4. Attribution

Requests carry no agent id. Options, in order of preference:
1. A per-request header Claude Code may add (to verify; none documented today).
2. Correlate the request's last `tool_result` ids with the ledger (`tool_use_id` is in
   both): exact for any request that follows a tool call, which is most of them.
3. Fallback: session-level only.

## 5. Conflicts and constraints (verified facts)

- **RTK loopback conflict.** RTK's SessionStart hook starts `rtk-proxy` when
  `ANTHROPIC_BASE_URL` points at a loopback address, and `rtk` warns
  ("ANTHROPIC_BASE_URL points at …, run `rtk llm-proxy start`, or remove
  env.ANTHROPIC_BASE_URL from settings.json"). A loopback URL for rma-proxy would be taken
  for RTK's. Options: (a) bind rma-proxy on a Unix socket behind a non-loopback name is not
  possible for HTTP clients, so (b) chain: Claude Code → rtk-proxy → rma-proxy → upstream,
  configuring RTK's upstream (if its documented config allows) to point at us; or (c)
  refuse to run when RTK's proxy is active and say so. Decide after testing (b); never
  silently fight over `ANTHROPIC_BASE_URL`.
- **OAuth (Pro/Max) clients** may not work with a custom base URL (reported by lean-ctx);
  the proxy is for API-key setups unless verified otherwise.
- **Prompt caching** is where most input cost goes; any transform that shifts bytes before
  a breakpoint turns cache reads (0.1×) into cache writes (1.25×). P2's rule exists for this.

## 6. Correctness rules

- Byte-identical forwarding unless a transform is enabled; a transform is applied only to
  content it can identify exactly, and the original is recoverable (`rma_recall`).
- Every transform is visible to the model (`[rma: …]` marker), as with cache hits.
- A transform that fails for any reason forwards the original request.

## 7. Measuring

`scripts/bench.sh` gets a fourth configuration (RTK + rma + proxy P1) once P1 exists; P2 is
enabled only if the benchmark shows a net reduction in **billed** tokens (cache reads and
writes weighted by price), not just in raw input tokens.

## 8. Implementation notes (verified 2026-12-14, Claude Code 2.1.x)

- **Transport.** hyper (HTTP/1.1 server) on a loopback address only (`proxy.listen`,
  default `127.0.0.1:8788`; anything else is refused), reqwest + rustls upstream. Request
  bodies are read whole (capped by `proxy.max_body_bytes`), responses stream through chunk
  by chunk. Hop-by-hop headers are dropped; `accept-encoding: identity` is sent upstream so
  `usage` can be read from the stream. Everything else, credentials included, is forwarded
  untouched and never logged (`RMA_LOG=rma_proxy=debug` logs header **names** only).
- **OAuth works.** A Claude Code session logged in with a subscription (Authorization
  header, not `x-api-key`) worked through the proxy; the lean-ctx report in §5 did not
  reproduce here.
- **Attribution.** Claude Code sends `x-claude-code-session-id` on every Messages request;
  it equals the hook payload's `session_id` (checked against the ledger). Agent-level
  attribution uses the newest `tool_result` whose `tool_use_id` is in the ledger, so the
  first request of each agent is session-only. Rows say which method applied
  (`tool_use`, `header`, `none`).
- **P2 dedup** (`proxy.dedup_tool_results`): a tool result whose text equals an earlier
  one in the same request (≥ `dedup_min_bytes`) becomes `[rma proxy: same output as the
  earlier <tool> "<arg>" result above (N bytes); not repeated]`. Errors and non-text
  results are left alone. The transform is a pure function of the conversation prefix, so
  what was sent on turn N is sent identically on turn N+1 (unit-tested); the JSON is
  re-serialized only when something changed.
- **P5 routing** (`[proxy.route]`, e.g. `Explore = "claude-haiku-5-5"`): applies only to
  requests attributed (via tool results) to a subagent of that type, so a subagent's first
  request keeps the requested model. Routed rows keep `routed_from`.
- **RTK's proxy.** rma-proxy doesn't start or stop RTK's. To chain them, point
  `proxy.upstream` at RTK's proxy URL.
- Not done: P3, P4; HTTP/2 from the client; Windows service management.
