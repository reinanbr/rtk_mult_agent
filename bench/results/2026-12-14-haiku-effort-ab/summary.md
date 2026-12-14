| workload | config | runs | cost USD | input tokens | output tokens | turns | wall s | keywords |
|---|---|---|---|---|---|---|---|---|
| multi | rma | 8 | 0.0143 (0.0128–0.0160) | 41,552 (41,262–42,121) | 2,564 (2,359–2,662) | 4.0 (4.0–4.0) | 22 (20–24) | 100% (100%–100%) |
| multi | rmaeffort | 8 | 0.0141 (0.0126–0.0155) | 41,106 (40,857–41,365) | 2,582 (2,412–2,769) | 4.0 (4.0–4.0) | 24 (19–29) | 100% (100%–100%) |
| multi | rtk | 8 | 0.0138 (0.0129–0.0149) | 44,168 (40,907–65,042) | 2,822 (2,455–3,905) | 4.1 (4.0–5.0) | 22 (19–25) | 100% (100%–100%) |

| rma run | bash calls | chained | cache lookups | served | hit rate | pointer tokens saved | RTK saved tokens (matched) |
|---|---|---|---|---|---|---|---|
| multi/rma | 7.1 (6.0–9.0) | 7.0 (6.0–9.0) | 22.9 (17.0–27.0) | 3.6 (3.0–4.0) | 16% (14%–18%) | 0 (0–0) | 2,114 (499–8,862) |
| multi/rmaeffort | 6.9 (5.0–9.0) | 6.9 (5.0–9.0) | 24.9 (19.0–37.0) | 3.6 (3.0–4.0) | 16% (8%–21%) | 0 (0–0) | 908 (488–1,301) |

### multi: change vs `none` (and vs `rtk`), means

| config | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|
| rma | - (+4.0%) | - (+9.2%) | - (-5.9%) | - (-9.2%) | - (+6.1%) | - (+4.1%) | - (+11.4%) | - (+0.0%) |
| rmaeffort | - (+2.2%) | - (+0.9%) | - (-6.9%) | - (-8.5%) | - (+4.2%) | - (+0.6%) | - (+4.2%) | - (+0.0%) |
| rtk | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) |

### multi: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | rtk | 1.50 | 1 | 1 | 3 | 3 | 1 | 1 | 1 | 1 |
| 2 | rmaeffort | 1.75 | 2 | 2 | 1 | 2 | 2 | 2 | 2 | 1 |
| 3 | rma | 2.38 | 3 | 3 | 2 | 1 | 3 | 3 | 3 | 1 |

### Overall rank (mean of the per-workload mean ranks)

| rank | config | score | workloads |
|---|---|---|---|
| 1 | rtk | 1.50 | 1 |
| 2 | rmaeffort | 1.75 | 1 |
| 3 | rma | 2.38 | 1 |
