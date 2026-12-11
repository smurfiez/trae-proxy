# trae-proxy

Use the models you already have in your **Trae** apps — GLM 5.3, DeepSeek,
Doubao, Kimi, Qwen and the rest of Trae's catalog — inside **OpenCode** and
other AI coding tools, without managing any separate API keys.

It works like this: a tiny local server (this project) sits on your own
computer, borrows the sign-in you already have in the Trae apps, and offers
those models to your tools in the standard format they understand. No
account changes, no new keys to look after. When you use a model, it spends
the same Trae credits your IDE uses.

```
OpenCode / your apps
        │
        ▼
   trae-proxy            ← runs on your computer (ports 8793 / 8794)
        │
        ▼
   your Trae sign-in → Trae's models
```

## Easiest way to install: ask your AI assistant

You don't need to build anything yourself. Open your AI coding assistant
**(OpenCode, Claude Code, Cursor agent, …)** on this computer, copy the
prompt below, paste it in, and let it do the install. It will check your
machine, build the program, start it, connect it to OpenCode, and test it —
then report back what it did.

````text
Set up trae-proxy on this machine for me. This project lets my AI coding
tools (OpenCode and anything else that accepts OpenAI-compatible local
endpoints) use the models from my signed-in Trae apps, through a small
local server on this computer. No separate API key is involved.

Safety rules:
- Never print, copy into commits, or upload any login tokens or API keys.
- The proxy reads Trae's stored sign-in. The only write it ever makes there
  is persisting a refreshed login token back into Trae's own storage file
  (the same file Trae itself updates) — never edit anything else by hand.
- Keep the proxy bound to 127.0.0.1 (this computer only) unless I explicitly
  ask for LAN access.

Steps:
1. Find the project. If ~/Projects/trae-proxy exists, work inside it.
   Otherwise stop and ask me where the trae-proxy source folder is.
2. Check Rust: run `cargo --version`. If cargo is missing, install Rust:
   macOS/Linux: curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
   Windows: winget install Rustlang.Rustup (then reopen the terminal).
   Then build: cargo build --release
3. Check sign-in: Trae CN and/or the international Trae app must be
   installed AND signed in on this machine (the proxy reuses that login).
   If neither is signed in, stop and tell me exactly which app to open and
   sign into. There is no keychain prompt — Trae stores its session in a
   plain file the proxy can read.
4. Start the CN instance (port 8793), by platform:
   - macOS: cp com.smurf.trae-proxy.plist ~/Library/LaunchAgents/ &&
     launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.smurf.trae-proxy.plist &&
     launchctl kickstart -k gui/$(id -u)/com.smurf.trae-proxy
   - Linux: mkdir -p ~/.config/systemd/user && cp trae-proxy.service
     ~/.config/systemd/user/ && systemctl --user daemon-reload &&
     systemctl --user enable --now trae-proxy
   - Windows: powershell -ExecutionPolicy Bypass -File .\trae-proxy.ps1 -Run
   - Anything else: run ./target/release/trae-proxy in the background.
5. If (and only if) the international Trae app is signed in, also start
   the INTL instance on port 8794: macOS uses
   com.smurf.trae-proxy-intl.plist the same way; elsewhere run with
   env PORT=8794 TRAE_REGION=intl TRAE_PROXY_LOG=trae-proxy-intl.log
   (on Linux, duplicate the systemd unit with those environment values).
6. Verify each running instance: curl http://127.0.0.1:PORT/healthz must
   answer ok, /v1/models must list models, and one tiny chat request must
   reply (model glm-5.3-flash). If token loading fails, report that plainly
   with the error — do not invent credentials; TRAE_ACCESS_TOKEN exists as
   an override (see README technical reference).
7. Register the models in OpenCode: first back up
   ~/.config/opencode/opencode.json (copy it with a dated .bak name). Then
   add providers.trae pointing at http://127.0.0.1:8793/v1 and, if INTL is
   running, providers.trae-intl pointing at http://127.0.0.1:8794/v1.
   Both use package "@opencode/ai/providers/openai-compatible" and
   settings.apiKey "anything" (a non-empty dummy; the proxy uses your
   Trae sign-in). Generate each provider's models from that instance's
   live /v1/models: name from "name", limit.context from "context_length",
   limit.output from "max_output_tokens", capabilities.tools from "tools",
   capabilities.attachment from "images". Friendly names: keep the
   catalog display name, and append " (free)" when the model's "free"
   flag is true. Preserve every existing key in the config file.
8. Test end to end: opencode run --model trae/glm-5.3-flash
   "Reply with exactly: OK" must answer OK, plus one prompt that makes the
   model run a bash echo command. Finish by reporting: which ports are
   running, how many models per region, the test results, log file
   locations, and the exact command to stop each instance.
````

## What you need beforehand

- **Trae CN and/or international Trae installed and signed in on this
  computer.** The proxy reuses that sign-in — there is nothing else to log
  into and no API key to create.
- About 10 minutes. If Rust isn't installed yet, your assistant installs it
  (step 2 in the prompt).

## Using your models afterwards

In OpenCode, pick from the `trae/` models (CN) or `trae-intl/` models
(international), exactly like any other provider. For example:

```
opencode --model trae/glm-5.3-flash
opencode --model trae/DeepSeek-V4-Pro-Official
opencode --model trae-intl/glm-5.3-flash
```

Good to know:

- **Which ones are free?** Check the `free` flag in `/v1/models` — right
  now the CN catalog charges the same per-call credit cost for every listed
  model, so treat none as free unless the flag says so. Each model also
  carries a `credits` price string.
- **Duplicate display names** (e.g. two “Seed-Code” entries with different
  ids) are suffixed in `/v1/models` so they stay tellable apart.
- Tool calling (the model running bash/edit/read tools in OpenCode) works
  on all listed models.
- Usage spends your Trae credits, same as using the IDE itself.

## Checking your credits

```
curl http://127.0.0.1:8793/v1/quota   # CN: total credits, remaining, % used
curl http://127.0.0.1:8794/v1/quota   # INTL: same snapshot, international account
```

For CN this reports your credit balance directly (monthly quota, amount
already consumed, and what remains), probed live from Trae's entitlement
endpoint.

## If something's wrong

- **“Model unavailable” in OpenCode** — the proxy probably isn't running.
  Restart it (see “Keep it running” below), or ask your assistant to check
  `curl http://127.0.0.1:8793/healthz`.
- **Keeps saying sign in again / 401** — open Trae CN (or the international
  app) and sign in once. The proxy refreshes its token automatically and
  also picks up the IDE's sign-in by itself; no restart needed.
- **Empty replies** — most models here think before answering, so a very
  small output limit gets spent on thinking. In OpenCode this is handled
  for you; direct API callers should allow a normal `max_tokens`.
- **Linux/Windows: “no token found”** — the proxy looks for Trae's storage
  file in the usual per-user app-data location. Make sure the signed-in
  Trae edition matches the instance's region, or set `TRAE_ACCESS_TOKEN`
  (see technical reference).

## Manual install (without an AI assistant)

```
cargo build --release
./target/release/trae-proxy     # CN on port 8793
# international, second terminal:
TRAE_REGION=intl PORT=8794 TRAE_PROXY_LOG=trae-proxy-intl.log ./target/release/trae-proxy
```

(macOS: `target/release/trae-proxy` — same binary name on Windows with
`.exe`.) Then register the providers in OpenCode as shown in the install
prompt above, or see “Using with opencode” in the technical reference.

---

## Technical reference

Everything below is the detail behind the friendly version above.

### How it works

```
your apps (OpenAI SDK, opencode, curl, …)
        │  OpenAI wire format: /v1/chat/completions, /v1/models
        ▼
   trae-proxy (this crate)
        │  Cloud-IDE-JWT <Trae IDE sign-in token>, IDE header set
        ▼
trae-api-cn.mchost.guru / core-normal.traeapi.us  ←  your Trae account & credits
```

- One async Rust process; stateless HTTP → HTTP(S) translation. Sister
  project of [freepi-proxy](https://github.com/smurfiez/freepi-proxy) and
  [codebuddy-proxy](https://github.com/smurfiez/codebuddy-proxy).
- `/v1/chat/completions` — streaming (SSE translated on the fly) and
  non-streaming. Upstream always streams, so the proxy always asks for
  SSE and collects it into one JSON reply for non-streaming clients.
- `/v1/models` — the backend's live chat catalog (fetched from
  `get_detail_param` at startup — `chat_v3` + `solo_agent` function
  scopes merged; restart to refresh), with context/output limits,
  tool/image flags, per-model `credits` and a `free` flag. Internal
  utility models (summary/title/fast-apply/…) and invisible entries are
  filtered out — except the **Auto routers**: the `solo_agent`
  `*-auto` configs (hidden in Trae's own picker) are listed with an
  “(Auto)” suffix, e.g. `kimi-k3-auto` → “Kimi-K3 (Auto)”, and route to
  the matching model server-side. Duplicate display names are suffixed
  with their credit price so pairs stay tellable apart.
- **Auto (virtual model)** — Trae's IDE picker Auto entry stores an empty
  model id with mode=Auto; on send, the IDE sends
  `model_selection_strategy:"auto"` with empty model fields and the
  gateway resolves the actual model server-side. The proxy replicates
  that exact lane: `auto` requests go to `llm_utils_chat` with empty
  `config_name`/`model`/`model_name` and `model_selection_strategy:"auto"`
  (`solo_agent` scope when the request carries tools, `chat_v3` otherwise
  — mirroring IDE surfaces). This is the same call the IDE's native
  harness makes. (The named gateway config behind IDE Auto,
  `doubao-for-auto`, is *not* callable directly — it fails with
  ModelLoading on both chat endpoints from outside the harness — which is
  why the empty-config lane matters.)
- Tool calling works — OpenAI `tools`/`tool_choice` are translated to the
  upstream wire shape (parameters as a JSON *string*, tool_choice as a
  string), and upstream tool-call fragments are accumulated into proper
  OpenAI `tool_calls`. Real `usage` (incl. reasoning and cached tokens)
  is passed through/collected; thinking arrives as `reasoning_content`.
- Auth is the IDE's own sign-in session, read from Trae's
  `storage.json` (`iCubeAuthInfo://icube.cloudide`): either plaintext
  JSON (international edition) or a base64 `tc` blob whose AES-128-CBC
  key material is derived from the blob itself (SHA-512 chain with a
  fixed salt) — no keychain/DPAPI involved, same format on every OS.
  Cached 60s; on upstream 401 the token is refreshed via Trae's
  `ExchangeToken` endpoint and the new session persisted back into
  `storage.json` (re-encrypted for `tc` editions), then retried once.
- Request/reply logging to a file, freepi-proxy style. No subprocesses.

### Regions: CN + international side by side

One process serves **one** region (catalog fetched from that region's
upstream at startup). Run two instances on different ports to use both:

| region | chat/catalog upstream | account host | IDE app |
| --- | --- | --- | --- |
| `cn` (default) | `https://trae-api-cn.mchost.guru` | `https://api.trae.cn` | Trae CN |
| `intl` | `https://core-normal.traeapi.us` | `https://grow-normal.trae.ai` | Trae (international) |

```
PORT=8793 HOST=127.0.0.1 ./target/release/trae-proxy                                  # CN
PORT=8794 HOST=127.0.0.1 TRAE_REGION=intl TRAE_PROXY_LOG=trae-proxy-intl.log \
  ./target/release/trae-proxy                                                          # INTL
```

`TRAE_REGION=intl` pins the international app's login and upstream;
without it the CN app and hosts are used. INTL core falls back to
`core-normal.trae.ai`, then `coresg-normal.trae.ai`. (CN is the verified
path; INTL follows the same protocol by symmetry and uses your
international sign-in when present.)

CN currently lists ~22 chat models (GLM 5.3/5.4, DeepSeek V4.x, Doubao
Seed 2.1/Code, Kimi K3, MiMo 2.6, MiniMax M3, Qwen 3.8, Step 5) — the
live catalog is authoritative, restart to refresh.

### Configuration (environment)

| var | default | meaning |
| --- | --- | --- |
| `PORT` | `8793` | listen port |
| `HOST` | `127.0.0.1` | bind address; `0.0.0.0` for LAN |
| `OPENAI_COMPAT_KEY` | *(unset = no auth)* | if set, clients must send `Authorization: Bearer <key>` |
| `MAX_CONCURRENT` | `3` | max in-flight backend calls (proxy self-throttle) |
| `TRAE_PROXY_LOG` | `trae-proxy.log` | log file path (in the working directory) |
| `TRAE_REGION` | `cn` | `cn` or `intl`: which IDE login/realm to use |
| `TRAE_ACCESS_TOKEN` | *(unset)* | use this token instead of reading the IDE storage |
| `TRAE_USER_ID` | *(unset)* | user id paired with `TRAE_ACCESS_TOKEN` (else read from the JWT) |
| `TRAE_REFRESH_TOKEN` | *(unset)* | refresh token paired with `TRAE_ACCESS_TOKEN` |
| `TRAE_UPSTREAM_BASE` | *(per-region default)* | override core host (testing) |
| `TRAE_APP_ID` | `6eefa01c-1036-4c7e-9ca5-d891f63bfcd8` | `x-app-id` override |
| `TRAE_IDE_VERSION` | `3.4.30` (cn) / `3.6.2` (intl) | `x-ide-version` override |
| `TRAE_APP_VERSION_CODE` | `20260901` | version-code headers; must stay ≥ `20260901` (see quirks) |
| `TRAE_USER_AGENT` | `Trae CN/3.4.3` / `Trae/3.6.2` | User-Agent override |

### Endpoints

| route | purpose |
| --- | --- |
| `GET /healthz` | `{"ok":true}` — no auth, no upstream call |
| `GET /v1/models` | live chat catalog for this instance's region |
| `POST /v1/chat/completions` | OpenAI chat; streaming translation or collected non-stream |
| `GET /v1/quota` | proxy-specific: `{region, upstream, quota}` — live entitlement snapshot from `ide_user_ent_usage`: `total_quota`, `total_balance`/`remaining_credits`, `consumed_amount`, `consumption_ratio`, trial status |

Any OpenAI client works against these (`base_url=http://127.0.0.1:8793/v1`).

### Upstream quirks

- **Version code gating:** `x-app-version-code` / `x-ide-version-code`
  must be a plain integer ≥ `20260901`. Older values serve a shrunken
  catalog and make modern chat fail with `4001 param is invalid`;
  dotted build strings are rejected outright.
- **Device fingerprint:** chat calls present a stable per-account device
  fingerprint derived from the user id (the shape public Trae relays
  use). Presenting the IDE's real machine ids on the modern chat
  endpoints trips risk control (`4011` rate limit) — catalog and quota
  accept either, chat does not.
- **Chat path:** `POST /api/ide/v2/llm_raw_chat` with the function scope
  (`chat_v3`/`solo_agent`) in the `X-Ide-Function` header, structured
  content parts (string content is rejected), and
  `config_name` + `__dev` `model_name` from the catalog. Errors arrive
  as SSE `error` events inside HTTP 200 — the proxy peeks at the first
  events and maps business codes to HTTP statuses (`4011→429`,
  `1005→402`, `4001/4023→400`, `4015/4019→401`, …) before committing.
- **Tools:** upstream wants `tools[].function.parameters` as a JSON
  string and `tool_choice` as a string (`"auto"`/`"required"`/… or a
  bare function name); OpenAI object forms are normalized. Tool-call
  fragments arrive as `partial_arguments` increments (or cumulative
  `arguments` snapshots — handled by prefix replacement).
- **Reasoning effort:** catalog `reasoning_effort_config.options`
  (`light`/`high`/`extra_high` subsets) — client `reasoning_effort`
  (`minimal/low/medium/high/xhigh`) is mapped down to the best supported
  level by rank.
- OpenCode's native tool tags in history are rewritten to neutral tags
  before forwarding — upstream mistakes them for its own tool protocol
  and aborts output mid-stream otherwise.
- 401 handling: refresh the token once, retry once if it changed, else a
  clear error; never loops. `session_id`/`conversation_id` are bound
  per request (an `X-Conversation-Id` client header is reused).

### Logging

Every request/reply logs to `trae-proxy.log` (or `TRAE_PROXY_LOG`),
mirrored to stdout:

```
[2026-12-11T07:55:38Z] POST /v1/chat/completions model=glm-5.3-flash stream=false msgs=1 tools=0
[2026-12-11T07:55:39Z] reply 200 model=glm-5.3-flash req=7d301324-…: OK
```

Streams log total bytes + first 1 KiB at close; non-2xx upstream bodies
log in full.

### Keep it running

**macOS (launchd)** — set `OPENAI_COMPAT_KEY` in the plist first if you want auth:

```
cp com.smurf.trae-proxy.plist ~/Library/LaunchAgents/
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.smurf.trae-proxy.plist
launchctl kickstart -k gui/$(id -u)/com.smurf.trae-proxy
# international instance on :8794 (optional, runs alongside CN):
cp com.smurf.trae-proxy-intl.plist ~/Library/LaunchAgents/
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.smurf.trae-proxy-intl.plist
launchctl kickstart -k gui/$(id -u)/com.smurf.trae-proxy-intl
```

Stop: `launchctl bootout gui/$(id -u)/com.smurf.trae-proxy`
(resp. `…-intl`).

**Linux (systemd user service)**:

```
mkdir -p ~/.config/systemd/user && cp trae-proxy.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now trae-proxy
loginctl enable-linger $USER    # keep running after logout
# INTL second instance: duplicate the unit with Environment=PORT=8794,
# TRAE_REGION=intl, TRAE_PROXY_LOG=trae-proxy-intl.log
```

**Windows** — PowerShell 5.1+:

```
winget install Rustlang.Rustup
powershell -ExecutionPolicy Bypass -File .\trae-proxy.ps1            # checks + build
powershell -ExecutionPolicy Bypass -File .\trae-proxy.ps1 -Run       # + start
```

Token comes from `%APPDATA%\Trae CN\User\globalStorage\storage.json`
(sign in to the IDE once first). For keep-alive use Task Scheduler or NSSM.

### Using with opencode

Add to `~/.config/opencode/opencode.json` (the install prompt above does
this for you, including generating every model from the live catalog):

```jsonc
{
  "providers": {
    "trae": {
      "name": "Trae",
      "package": "@opencode/ai/providers/openai-compatible",
      "settings": { "baseURL": "http://127.0.0.1:8793/v1", "apiKey": "anything" },
      "models": {
        "glm-5.3-flash": {
          "name": "GLM-5.3-Flash",
          "limit": { "context": 116000, "output": 8192 },
          "capabilities": { "tools": true, "attachment": true }
        }
      }
    }
  }
}
```

`apiKey` is ignored unless the proxy runs with `OPENAI_COMPAT_KEY`, but must
be non-empty. Repeat as `trae-intl` → `:8794` for the international
instance (different catalog — generate its models from
`http://127.0.0.1:8794/v1/models`).

### Troubleshooting

| symptom | cause / fix |
| --- | --- |
| proxy exits: “No Trae login token found” | IDE never signed in, or wrong edition for the region. Sign in to Trae CN/INTL once, or set `TRAE_ACCESS_TOKEN` (+ `TRAE_USER_ID`). |
| `401` on every request | stored session expired — re-login in the IDE; proxy refreshes automatically after 401, no restart needed |
| `429 …rate limit (4011)` | upstream risk control for the chat endpoint; wait a few minutes and retry — don't hammer it, each retry can extend the window |
| `402 …(1005)` / quota errors | Trae credits exhausted for this account/period — check `GET /v1/quota`, claim daily check-in credits in the IDE |
| `400 …param is invalid (4001)` | usually a stale `TRAE_APP_VERSION_CODE` override below `20260901`, or an unknown model id (4023) — check `GET /v1/models` |
| empty replies, `finish_reason: "length"` | reasoning model spent a tiny `max_tokens` thinking; raise the budget |
| `unknown model` 400 | id not in startup catalog — check `GET /v1/models`, restart proxy to refresh |
| `proxy busy` 429 | more than `MAX_CONCURRENT` (default 3) in-flight calls; raise it |

## Disclaimer

Unofficial companion to Trae — uses the login session your local IDE
apps store on your machine, within the same account limits as the IDE
itself. For **personal use on your own machine/network**: no multi-tenant
auth, rate limiting, or billing; not affiliated with or endorsed by
ByteDance. Using IDE credentials outside the IDE may violate Trae's
terms — keep it off the public internet, and expect to re-login in the
IDE if upstream behaviour changes.

## License

MIT — see [LICENSE](LICENSE).
