| workload | config | runs | cost USD | input tokens | output tokens | turns | wall s | keywords |
|---|---|---|---|---|---|---|---|---|
| multi | rmaroute | 8 | 0.0843 (0.0770–0.1203) | 39,523 (39,213–39,812) | 1,920 (1,814–2,122) | 4.0 (4.0–4.0) | 26 (23–30) | 100% (100%–100%) |
| multi | rmaroutelow | 8 | 0.0780 (0.0763–0.0816) | 39,521 (39,276–39,685) | 1,781 (1,664–1,868) | 4.0 (4.0–4.0) | 26 (23–35) | 100% (100%–100%) |
| multi | rtk | 8 | 0.2765 (0.2608–0.3002) | 39,756 (39,028–40,345) | 1,920 (1,720–2,113) | 4.0 (4.0–4.0) | 28 (24–30) | 100% (100%–100%) |

| rma run | bash calls | chained | cache lookups | served | hit rate | pointer tokens saved | RTK saved tokens (matched) |
|---|---|---|---|---|---|---|---|
| multi/rmaroute | 9.5 (8.0–11.0) | 9.5 (8.0–11.0) | 30.4 (24.0–37.0) | 3.4 (3.0–4.0) | 12% (8%–17%) | 0 (0–0) | 543 (0–1,405) |
| multi/rmaroutelow | 8.9 (8.0–11.0) | 8.8 (8.0–11.0) | 29.0 (24.0–32.0) | 3.6 (3.0–4.0) | 13% (9%–15%) | 0 (0–0) | 378 (0–655) |

### multi: change vs `none` (and vs `rtk`), means

| config | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|
| rmaroute | - (-69.5%) | - (-11.0%) | - (-0.6%) | - (-0.0%) | - (-8.6%) | - (-4.3%) | - (-23.6%) | - (+0.0%) |
| rmaroutelow | - (-71.8%) | - (-14.2%) | - (-0.6%) | - (-7.3%) | - (-9.5%) | - (-4.4%) | - (-19.9%) | - (+0.0%) |
| rtk | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) |

### multi: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | rmaroutelow | 1.12 | 1 | 1 | 1 | 1 | 1 | 1 | 2 | 1 |
| 2 | rmaroute | 1.75 | 2 | 2 | 2 | 2 | 2 | 2 | 1 | 1 |
| 3 | rtk | 2.75 | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 1 |

### Overall rank (mean of the per-workload mean ranks)

| rank | config | score | workloads |
|---|---|---|---|
| 1 | rmaroutelow | 1.12 | 1 |
| 2 | rmaroute | 1.75 | 1 |
| 3 | rtk | 2.75 | 1 |
