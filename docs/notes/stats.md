# Tokens and cost per day (`/stats`)

Every reply's usage is an event in its session's log, priced when it arrived. So the page is a sum over the logs
(`session/usage.rs`), and nothing is counted while forge runs. This is what "sessions are events" buys: a question nobody
had thought of when the logs were written can still be answered from them.

- Rejected: a counter file that each run adds to. Several forge processes would write it at once, it could disagree with
  the logs, and it would start at zero today.
- The price is the one logged with the reply, so a later price change does not rewrite old days.
- A log's times are UTC; a day is one of the person's own time zone.
- A sub-agent's replies are only in its own log, which is in the same directory, so they are counted once.

The request that sums up a long chat (compaction) is logged as `usage` with `summary: true`, also when its answer was
refused, since that is billed too. The mark matters: the newest `usage` otherwise says how full the context is, and
decides when to compact. Logs from before this have no record of those requests.

Not counted: deleted logs and replies that failed half-way. Costs are estimates from the published prices, not the provider's bill.

NAIVE: all logs are read each time the page is opened.
