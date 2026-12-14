| workload | config | runs | cost USD | input tokens | output tokens | turns | wall s | keywords |
|---|---|---|---|---|---|---|---|---|
| multi | rma | 8 | 0.2327 (0.0847–0.2684) | 40,063 (39,981–40,359) | 2,070 (1,840–2,423) | 4.0 (4.0–4.0) | 27 (24–31) | 100% (100%–100%) |
| multi | rmaroute | 8 | 0.0838 (0.0768–0.1196) | 39,518 (39,214–39,872) | 1,922 (1,857–1,996) | 4.0 (4.0–4.0) | 25 (21–29) | 100% (100%–100%) |
| multi | rtk | 8 | 0.2604 (0.2441–0.2844) | 39,758 (39,649–39,905) | 1,964 (1,913–2,048) | 4.0 (4.0–4.0) | 27 (25–31) | 100% (100%–100%) |

| rma run | bash calls | chained | cache lookups | served | hit rate | pointer tokens saved | RTK saved tokens (matched) |
|---|---|---|---|---|---|---|---|
| multi/rma | 8.5 (7.0–10.0) | 8.5 (7.0–10.0) | 28.9 (21.0–36.0) | 3.2 (3.0–4.0) | 12% (9%–14%) | 0 (0–0) | 331 (0–1,236) |
| multi/rmaroute | 8.0 (7.0–10.0) | 8.0 (7.0–10.0) | 26.1 (23.0–32.0) | 4.0 (4.0–4.0) | 15% (12%–17%) | 0 (0–0) | 427 (0–706) |

### multi: change vs `none` (and vs `rtk`), means

| config | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|
| rma | - (-10.6%) | - (-3.9%) | - (+0.8%) | - (+5.4%) | - (+1.6%) | - (-0.6%) | - (-7.2%) | - (+0.0%) |
| rmaroute | - (-67.8%) | - (-12.6%) | - (-0.6%) | - (-2.2%) | - (-7.3%) | - (-4.0%) | - (-25.1%) | - (+0.0%) |
| rtk | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) |

### multi: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | rmaroute | 1.00 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 |
| 2 | rma | 2.25 | 2 | 2 | 3 | 3 | 3 | 2 | 2 | 1 |
| 3 | rtk | 2.38 | 3 | 3 | 2 | 2 | 2 | 3 | 3 | 1 |

### Overall rank (mean of the per-workload mean ranks)

| rank | config | score | workloads |
|---|---|---|---|
| 1 | rmaroute | 1.00 | 1 |
| 2 | rma | 2.25 | 1 |
| 3 | rtk | 2.38 | 1 |
