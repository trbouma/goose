# Funded inference through Clear402

Use the CLI built from this fork. Ordinary Goose providers and API-key
configuration stay available. Clear402 is hidden unless you opt in.
## Discover coding models for free

Run `goose clear402 models` to see compatible Inference Credit offers.
For each model, check the route, tool support, output limit and price.
Mistral Small offers fixed-price coding, while Qwen3 Coder offers metered
coding. A text-only offer for the same model does not qualify.

Goose reads the fixed and metered coding catalogues before each new
purchase. It checks the Clear Brazil mint, unit and keyset and requires
non-streaming tool support. A fixed price is in credits per call.
Metered rates are credits per million uncached input, cached input and
output tokens. Set `GOOSE_CLEAR402_MAX_CHARGE` for metered purchases
or fixed offers above one credit. The local ceiling is 10,000 credits.
A smaller requested output limit takes precedence over the advertised maximum.
Standard mode can reduce output further to fit the budget.

The setup check requests an unpaid HTTP 402 challenge. Recovery and
cancellation use the saved route and terms even after a catalogue change.
Set `GOOSE_CLEAR402_DISCOVERY=1` to register the provider. Discovery
does not open the payment journal or authorize spending.

For the broader fixed-price inventory use `goose clear402-rates` or
`goose clear402-rates --json`, including offers without coding support.

## Reading an offer

A model may have several prices in different credits. The inventory lists
each model once. The command shows a row for each offer. Prices are per
call. The maximum tender is the largest token value advertised for payment
with change. A listed fee cap is separate from the base price.

The JSON output includes the full model ID, route, mint, unit, keyset
and any advertised Lightning price. A missing route ID means the offer
uses the mint and unit selector. A friendly credit name alone cannot
identify a balance. These prices are for comparison only. They do not
authorize spending or establish tool support.

## Load a small allowance

Use a build with the default system keyring enabled. Issue one Bech32m
(`cashub1…`) or original `cashuB` token worth **1 to 100,000 Inference Credits** in OakGate. Choose only
the amount you are prepared to spend. This is one local balance shared
across sessions in the same Goose profile. The full remaining token goes
to Clear402 on each purchase. The token itself limits total spending,
including summaries and background inference in an enabled session.
Goose skips automatic session titles for Clear402. Unnamed sessions
keep their default name. Use `--name score-fix` to choose one yourself.
Naming a session costs no credits.

For a two-credit example, copy the token on your Mac and run these commands
in a trusted terminal outside the agent.

```sh
pbpaste | goose clear402 fund --amount 2
goose clear402 balance
```

Keep the token out of prompts, arguments, environment variables and
project files. Clear the clipboard after loading. Goose checks the amount,
mint, unit, full keyset and proof structure locally. Only settlement
establishes spendability. Never spend another copy. Funding cannot
overwrite a positive balance or pending operation. Load another token
once the balance reaches zero.

### Return unused credits on macOS

Pause the session and use a trusted Terminal window with the same Goose
profile. Run `goose clear402 balance` first. Resolve any pending payment
or change refresh before cashing out.

1. Run `goose clear402 cash-out` to copy the full remaining balance to the
   Mac clipboard as Bech32m. Goose locks the credits before copying.
2. In OakGate, choose **Scan → Paste from clipboard** and redeem once.
   If copying fails, run the same command again. For a wallet requiring
   the original format, run `goose clear402 cash-out --format cashuB`.
   Both formats spend the same proofs. Changing format makes no mint call.
3. **Wait for your wallet to confirm redemption.** Clear your clipboard,
   then run `goose clear402 confirm-cash-out`. This removes the encrypted
   local copy and lets you fund Goose again. Goose relies on your confirmation
   and does not check redemption with the mint.

If redemption is uncertain, leave the cash-out pending and check the wallet.
You can reopen Goose and copy the same token until you confirm. Use this
version of Goose while a cash-out is pending. Earlier builds cannot read
that state. Keep clipboard history and synced devices in mind when handling
bearer credits.

Goose normalizes shared tokens to the original `cashuB` bytes before proof
checks, payments and refresh. Existing payment and recovery records need
no conversion. The sharing format adds a checksum and does not encrypt the token.

## Run a coding session

Start in a disposable project with minimal tools and manual approval.
Limit tool access to that workspace. Run this command only when ready to
spend. Leave the variables unset in your normal shell startup files.

```sh
GOOSE_CLEAR402_DISCOVERY=1 GOOSE_CLEAR402_SPEND=1 \
  goose session --provider clear402 \
  --model openrouter://mistralai/mistral-small-3.2-24b-instruct
```

Try asking Goose to inspect a small scoring function and explain a
duplicate increment. A request to read a file costs one credit if the
model replies with a tool call. Sending the result back for a diagnosis
costs another. Goose controls tool permissions. A turn can contain
multiple tool calls. Clear402 returns one complete response per purchase.
The pilot accepts text and function tools. The gateway limits requests
to 128 messages, 64 tools, 65,536 compact JSON characters and a 96 KiB
body. Reduce enabled extensions or context if the unpaid check fails.

## Metered Qwen3 Coder 480B

Run `goose clear402 qwen` to check the gateway's Qwen offer without
spending credits or opening the payment journal. When configured, run
the following from a disposable project directory.

```sh
GOOSE_CLEAR402_DISCOVERY=1 GOOSE_CLEAR402_SPEND=1 \
GOOSE_CLEAR402_MAX_CHARGE=10000 GOOSE_MAX_TOKENS=16384 \
goose session --no-profile --with-builtin developer --provider clear402 \
  --model openrouter://qwen/qwen3-coder
```

The gateway pays OpenRouter. Goose uses your existing Inference Credits
and discovers the coding rates before each new purchase. The original
`metered-v1` Qwen offer charges one credit per input or output token.
For `metered-v2`, inspect the three rates with `goose clear402 qwen`.
They can change between turns. Goose checks the rate version, compares
the unpaid quote with the offer and saves those terms before payment.
The 100,000-credit maximum tender is separate from the 10,000-credit
per-call ceiling. Standard mode budgets the reply conservatively. Set
`GOOSE_CLEAR402_CONTEXT_POLICY=pass-through` for this command only if
the operator enables it. That permits a full 16,384-token reply under
the same charge ceiling. Each model turn is a separate purchase.

Recovery and verified cancellation use the original model's saved route
even after switching sessions. Check `goose clear402 balance` first.
The existing `goose clear402 metered` command still checks DeepSeek.

## Metered DeepSeek coding

Historical example. Check the active coding catalogue before use.

Run `goose clear402 metered` to inspect the live coding offer without opening
your balance or buying inference. The same DeepSeek model may appear in
`clear402-rates` at a fixed price for chat. Goose uses only
`metered-numes-deepseek-1017-coding` for this model. It never switches
between the two prices or falls back to Mistral.

For a funded session, choose a maximum charge per model turn in whole
credits from 1 to 10,000. At the original rates the following example allows up to **5 credits per
turn**. Each response, including a request for a tool, is a separate
purchase. Multiple turns can consume the full balance.

```sh
GOOSE_CLEAR402_DISCOVERY=1 GOOSE_CLEAR402_SPEND=1 \
  GOOSE_CLEAR402_MAX_CHARGE=5 \
  goose session --provider clear402 \
  --model numes-btc://deepseek/deepseek-v4.1-flash-1017
```

Goose checks the Numes BTC coding offer, mint, unit, keyset and rates.
It requests an unpaid quote capped at the smaller of your per-turn limit
and remaining allowance. The gateway sees the conversation and available
tool definitions during quoting. Keep secrets out of the workspace.

Goose accepts three legacy rate pairs for this model under `metered-v1`. Always inspect the offer
before choosing a spending limit.

| Pilot | Input per million | Output per million | Example turn ceiling |
| --- | ---: | ---: | ---: |
| Original | 1,000 | 4,000 | 5 |
| 100× | 100,000 | 400,000 | 1,000 |
| One credit per token | 1,000,000 | 1,000,000 | 4,000 |

At one credit per token, a 10,000-credit ceiling leaves 5,648 serialized
input bytes after allowing 256 for overhead and 4,096 for output.
Longer inputs reduce the reply budget. Goose accepts output limits of
up to 16,384 tokens. Include
tools and history when sizing the ceiling. The setup check only requests
an unpaid quote. It never raises your spending limit.

For the larger experiment, verify that the metered offer accepts a tender
of 100,000 and the gateway supports refreshing that much change. The full
balance must fit the selected route even if the authorized charge is
smaller. Goose refuses the purchase before tender if either limit is too
low. Fixed-price Mistral keeps its own advertised limit.

An 80,000-credit token with `GOOSE_CLEAR402_MAX_CHARGE=4000` still
authorizes at most 4,000 credits per turn. At one credit per token,
895 tokens cost 895 credits and leave 79,105. The per-turn setting
remains mandatory and cannot exceed 10,000. During recovery the full
tender stays reserved until settlement or verified cancellation.

If a profile already holds credits, keep it intact. For a separate test
balance, set an absolute `GOOSE_PATH_ROOT` for the experiment in a new
terminal before funding. Use the same path for the session, balance and
recovery commands, and keep the directory until the allowance is spent.
This separates local files while retaining the system keyring.

### Pass-through for metered DeepSeek

To keep Goose’s ordinary conversation intact and skip the conservative
input estimate, use this policy for one session with a supporting gateway.

```sh
GOOSE_CLEAR402_DISCOVERY=1 GOOSE_CLEAR402_SPEND=1 \
GOOSE_CLEAR402_MAX_CHARGE=10000 GOOSE_CLEAR402_CONTEXT_POLICY=pass-through \
goose session --no-profile --with-builtin developer --provider clear402 \
  --model numes-btc://deepseek/deepseek-v4.1-flash-1017
```

Goose checks the quote for explicit pass-through terms before paying.
There is no automatic fallback. The gateway charges actual reported usage
up to the smaller of your remaining allowance and per-call ceiling.
One assignment can require many calls. The entire token remains reserved
during a purchase. The mode is saved with the quote for recovery even
if a new session uses another policy.

The DeepSeek coding offer can allow up to 16,384 output tokens. Goose
honors smaller requested limits. The 10,000-credit per-call ceiling still
holds even if actual usage exceeds it. Tool, message and payload
limits still apply. The usual byte-based budgeting examples below apply
to standard and credit-aware policies.

### Choosing a context policy

### Extended DeepSeek history

Goose checks the signed coding offer before submitting payment. An extended
offer allows 262,144 compact JSON characters and a 384 KiB request body.
Older gateways keep the original 65,536-character and 96 KiB limits.
In pass-through mode Goose also carries an encrypted continuation on the
first tool call of a reply when available. Keep that metadata with the
tool call. It is excluded from tool arguments and the `clear402 last`
display. A retry uses the saved body even if the session policy changes.

A failed coding turn may report the effective output limit, provider input
and output counts and finish reason. Counts are diagnostic. A reservation
still requires recovery or verified cancellation.

**Standard is the default.** Leave `GOOSE_CLEAR402_CONTEXT_POLICY` unset
or set it to `standard`. Goose keeps its normal conversation management.
The Clear402 provider passes the resulting messages and tools through
without rewriting older results, adding inspection summaries or creating
handoffs. The quote may allow a shorter reply. If the request cannot fit,
Goose stops before payment. Try a shorter session or fewer tools.

To opt into the previous behavior, run this before starting Goose in
the same terminal, keeping your existing spending limit and profile.

```sh
export GOOSE_CLEAR402_CONTEXT_POLICY=credit-aware
```

Run `unset GOOSE_CLEAR402_CONTEXT_POLICY` before the next session to
restore standard mode. An unknown value blocks new metered quotes.
The setting applies only to new Clear402 metered DeepSeek requests.
Both modes verify the quote, enforce the same limits and save change.
Switching modes never rewrites a pending payment. Use
`goose clear402 balance` to check charges and remaining credits.

### Credit-aware context management

Before each new metered DeepSeek quote, Goose uses the smaller of the
remaining balance and `GOOSE_CLEAR402_MAX_CHARGE`. It budgets one input
token per byte of compact request JSON plus 256 tokens, and tries to leave
room for the requested reply (subject to the advertised limit and remaining budget). At 100× rates,
1,864 remaining credits allow 18,640 weighted units. Reserving 4,096 units
for 1,024 output tokens leaves 14,288 bytes for the request after overhead.
This is a conservative estimate. Settlement uses actual reported usage.

Goose watches for consecutive inspections of the same file in the current
user turn. It recognizes simple `cat`, `head -n`, `sed -n 'N,Mp'` and
numbered `awk` reads, including a leading `cd directory &&`. When at least
half of a requested range overlaps earlier reads, Goose can include a
short progress note in an older tool result. The note records requested
ranges, repeat count and confirmed edit or write responses. A request
for lines does not prove those lines were returned or understood.

During a read loop, Goose asks the model to advance the task or identify
the missing detail. This is a hint. It cannot prevent another read.
An edit, failed command, unrelated tool, different file or parallel batch
breaks the sequence. A subsequent verification read starts fresh. Goose
rebuilds the latest progress note locally and flags past reads as potentially
stale after another action. A new user message resets this tracking.

Goose replaces identical older outputs with a reference to the later
result when that saves space. Under budget pressure it can keep just
the first and last 80 bytes of older inspections, respecting UTF-8
boundaries. The note is omitted if it cannot fit. The usual trimming
pass can still shorten other older results over 640 bytes to roughly
256 bytes at each end. The newest tool result group stays intact.

### Automatic context renewal (credit-aware only)

On a new metered DeepSeek turn, Goose tries ordinary trimming first. If
the estimate still leaves fewer than 512 output tokens (or the smaller
requested reply), Goose tries a shorter handoff. It also tries renewal
when history exceeds 128 messages or the compact request is too large.
For example, with 1,791 credits left at 100× rates and a 2,000-credit
ceiling, the maximum is 1,791. An input bound above 15,862 leaves fewer
than 512 output tokens.

Goose builds the handoff locally from completed tool exchanges since the
latest user message. It counts recognized inspections, describes up to
four recent confirmed edits or writes with brief excerpts, and lists
requirements to check against the current files. These are verification
targets. A successful edit alone does not prove a feature is complete.
Goose keeps the full user request, system instructions, tool definitions
and latest tool exchange, including parallel results. The handoff replaces
older history only in the outgoing request. The local session stays intact.

For example, if the game already has star styles and HTML, the handoff can
show both edits and remind the model to check rating thresholds and reset
behavior. The model can then focus on the missing JavaScript.

Renewal makes no separate model call and starts no new session. The
handoff counts toward the usual input charge. Goose uses the shorter
request only if it saves space. `goose clear402 balance` reports context
adjustments for the most recent settled turn. This includes both trimming
and renewal.

An excerpt may omit relevant code. Use a targeted reread when necessary.
If instructions, tool definitions or recent results still leave too little
room, the quote may allow a shorter answer. If no output fits, Goose
stops before payment. A fresh session or fewer tools may still be needed.
Renewal does not increase your cap or guarantee completion.

Recovery reuses the exact saved request. It never trims a pending turn.
Goose remembers both the original and submitted versions of the last
shortened turn to prevent accidental repeat purchases.

### Settlement

For `metered-v2`, the offer gives whole credits per million tokens.
Goose verifies the receipt against the saved quote. It subtracts
`usage.prompt_tokens_details.cached_tokens` from total prompt tokens
to find uncached input. A missing or inconsistent cached count in a
v2 receipt stops settlement and keeps the reservation for recovery.

```text
weighted = uncached_input × input_per_million
         + cached_input × cached_input_per_million
         + output × output_per_million
credits = ceil(weighted / 1,000,000)
```

The cached rate can range from zero to the uncached rate. Standard
and credit-aware modes budget for a cache miss. With both input rates
at zero and output at 4,000,000 per million, 267 output tokens cost
1,068 credits. A 10,000-credit ceiling allows 2,500 output tokens
in Standard mode. Pass-through applies the ceiling after rounding.
Context size and message limits still apply when input is free.

For `metered-v1`, Goose checks the saved terms and token counts, then
rounds up `(input × input_rate + output × output_rate) / 1,000,000` once
per response. At 100×, 842 input and 53 output tokens cost 106 credits.
At one credit per token, the same usage costs 895 and returns 9,105
from a 10,000-credit allowance. Run `goose clear402 balance`
to see the last metered charge, token counts and remaining credits.
Nonzero change is refreshed through the same funding gateway as Mistral.

Recovery uses the saved quote, cap, route and retry key even if the
environment changes. Keep using this build for pending metered purchases.
An older build cannot interpret metered recovery data.

## Check your balance during a session

Type `/balance` at the interactive Clear402 prompt to see how many
Inference Credits are available or reserved. Goose reads the local
journal without calling a model, spending credits or retrying a payment.

After each visible model response, including a tool request, Goose
shows the current balance. These lines stay in the terminal and out of
the conversation, JSON output and model context. If the journal is busy
or locked, try `/balance` again when the operation finishes.

## Recovery

Run `goose clear402 balance` to see how much is available or reserved.
A pending operation blocks new purchases across processes.

| Situation | Command and effect |
| --- | --- |
| Lost payment reply | `goose clear402 recover` resubmits the saved request with its original token, quote and retry key. It may complete the original purchase. |
| Interrupted change refresh | Use the same recovery command promptly, within 24 hours. Only the refresh is retried. After the window closes, preserve the journal for review. |
| Unresolved purchase you want to stop | `goose clear402 cancel` releases the token only after verifying the gateway's zero-charge receipt for that specific payment. It cannot cancel a refresh. |
| Review after a crash | `goose clear402 last` prints the last settled assistant message as JSON. Inspect the project and any prior tool effects before continuing. |

Recovery never executes tools or inserts messages into a running session.
The last reply is replaced on the next successful purchase or new funding.
If verification fails, preserve the journal and the keyring entry.
Do not reload the original token or restore an outdated journal.

### Reading errors

An unpaid HTTP 413 means the request body is too large. Reduce the
conversation history or enabled tools. No payment was submitted.

After a paid request, Goose reports an output limit only when Clear402
confirms the provider stopped for length. For a smaller edit, first
verify cancellation of the original purchase. Invalid tool responses
and unavailable providers have separate messages. An unexplained 502
does not establish what happened. Check the balance and use the
recovery commands above. A failed refresh follows settlement and
requires recovery of the change, never a second purchase.

### Coding timeouts

Goose waits up to 270 seconds for a Clear402 coding request, including a
replay. It sends `X-Clear402-Coding: 1` on the Mistral chat request so
the proxy can allow 240 seconds of upstream inactivity. Clear402 gives
the model 180 seconds. Funding, cancellation and refresh retain their
existing 120-second client timeout.

A timeout during the unpaid challenge sends no credits. A timeout after
submission leaves the payment reserved. Check `goose clear402 balance`
and recover the saved operation or verify cancellation before starting
again. The client distinguishes an inference timeout from a proxy timeout
and its own deadline. Neither a timeout nor an HTTP error proves that
a payment can safely be reused.

## Storage and trust

The provider talks only to [Clear402](https://compute.safebox.dev).
It checks the coding offer and unpaid challenge before attaching tender.
It saves the payment before transmitting it, then saves the reply and
validated change before requesting a free replacement through the Funding
Gateway. Exact payment ends with a zero balance. Neither a customer
provider API key nor a direct mint connection is needed.

The encrypted file `clear402/balance.v1` in Goose's state directory
uses a dedicated system keyring key. Keep both available. Encryption
protects stored data but cannot isolate hostile code running with your
user privileges. Goose's normal conversation history is separate. The
gateway and mint can see the bearer tokens during assisted exchange.
The model provider receives the code and tool results you include.

[Clear402 model discovery](https://trbouma.github.io/clear402/api-reference/models/)
· [Funded Software Development](https://trbouma.github.io/clear402/milestone-018/)

### Local coding with Boumster

From a small project directory, run `/path/to/goose/scripts/clear402-local.sh`
with this fork's CLI on PATH or set `GOOSE_BIN` to its absolute path. This
starts an interactive session using your existing Clear402 allowance.
The model runs on Boumster through Clear402. Prompts and tool results leave
your computer. Review tool requests before approving them.

Goose discovers `qwen3:8b` in the metered coding catalog. The profile
uses standard mode and caps each call at 1,024 Inference Credits and
2,048 output tokens. At 500,000 credits per million output tokens, a
101-token reply costs 51 credits. Input and cached input are free.
One task can take several paid calls. Use `/balance` to check remaining funds.

The compact recipe leaves room for tools in the 8,192-token context.
Ask for focused edits and short tool results. Start a fresh session with
a short handoff if the gateway declines a large request before payment.
For pending payments use the existing recovery commands before retrying.

When a metered coding offer advertises a context window, standard and
credit-aware modes automatically reduce the requested answer length to fit
the remaining space before asking for a quote. Goose keeps the spending
ceiling in place. Shorter answers are billed on actual usage. If even one
output token cannot fit, start a fresh session with a short handoff.
