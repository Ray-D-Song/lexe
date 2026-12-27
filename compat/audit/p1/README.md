# Node 24 P1 inventory

See the [grouped results](RESULTS.md) for the comparison and outstanding cases.

The reference is the [Linux GNU safety run](../safety/RESULTS.md) at 87570835 with Node v24.3.0 and seed 12345. The inventory covers all 3,184 observations labelled P1 out of 100,265. It includes 156 timeouts and 12 bad outputs. The unit of acceptance is the full ID, including separate strict and sloppy modes. The 606 diagnostic groups are for investigation. A single implementation change can resolve several groups and several modules can contribute to the same group.

| Suite | Observations | Files or registered tests | Groups within suite |
| --- | ---: | ---: | ---: |
| Test262 | 1,760 | 881 | 76 |
| Node upstream | 1,385 | 1,385 | 504 |
| WPT | 39 | 39 | 30 |

Group names shared across suites count once in the total. Each row of baseline.tsv contains the initial diagnostic group, suite and exact ID. These labels are separate from the severity classifier.

Use the same source trees, isolation and exclusions as the [full audit](../README.md). To select one group or suite for local iteration, supply its IDs to the regular runner.

```sh
node compat/audit/p1/check.mjs --list test262 regexp. > /tmp/regexp.ids
node compat/audit/p1/check.mjs --list upstream > /tmp/upstream.ids
node compat/audit/p1/check.mjs "$RUN/report/cases.jsonl"
```

The comparison requires the complete original inventory, a pass for every frozen P1 ID and no additional P0 or P1. Skipping, changing priority, losing the Node reference, or dropping observations cannot satisfy it. Keep the safety probes and stability checks as separate gates.
