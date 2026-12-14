| workload | config | runs | cost USD | input tokens | output tokens | turns | wall s | keywords |
|---|---|---|---|---|---|---|---|---|
| multi | none | 3 | 0.0144 (0.0139–0.0149) | 40,823 (40,709–40,896) | 2,561 (2,426–2,745) | 4.0 (4.0–4.0) | 26 (21–30) | 100% (100%–100%) |
| multi | rma | 3 | 0.0150 (0.0140–0.0166) | 41,227 (40,974–41,723) | 2,657 (2,536–2,756) | 4.0 (4.0–4.0) | 25 (22–30) | 100% (100%–100%) |
| multi | rtk | 3 | 0.0139 (0.0138–0.0141) | 40,984 (40,965–41,007) | 2,557 (2,351–2,696) | 4.0 (4.0–4.0) | 22 (21–23) | 100% (100%–100%) |
| sessions | none | 3 | 0.0145 (0.0134–0.0164) | 265,877 (236,081–283,849) | 4,488 (4,283–4,835) | 13.3 (12.0–14.0) | 10 (10–10) | 100% (100%–100%) |
| sessions | rma | 3 | 0.0140 (0.0129–0.0147) | 241,141 (202,293–283,606) | 4,500 (3,843–4,846) | 12.7 (10.0–15.0) | 10 (9–12) | 100% (100%–100%) |
| sessions | rtk | 3 | 0.0141 (0.0137–0.0146) | 246,391 (240,382–251,598) | 4,620 (4,514–4,674) | 13.0 (12.0–15.0) | 10 (9–11) | 100% (100%–100%) |
| single | none | 9 | 0.0040 (0.0033–0.0048) | 67,498 (60,470–92,997) | 1,145 (983–1,416) | 3.1 (3.0–4.0) | 7 (6–10) | 93% (67%–100%) |
| single | rma | 9 | 0.0045 (0.0040–0.0059) | 87,907 (65,015–120,799) | 1,385 (984–2,166) | 4.1 (3.0–7.0) | 9 (7–13) | 96% (67%–100%) |
| single | rtk | 9 | 0.0043 (0.0039–0.0057) | 76,713 (62,966–124,974) | 1,271 (1,035–1,589) | 3.6 (3.0–5.0) | 8 (7–11) | 100% (100%–100%) |

| rma run | bash calls | chained | cache lookups | served | hit rate | pointer tokens saved | RTK saved tokens (matched) |
|---|---|---|---|---|---|---|---|
| multi/rma | 8.7 (7.0–10.0) | 8.7 (7.0–10.0) | 21.0 (17.0–28.0) | 0.3 (0.0–1.0) | 2% (0%–6%) | 0 (0–0) | 33 (0–100) |
| sessions/rma | 9.7 (7.0–12.0) | 9.0 (7.0–11.0) | 13.3 (12.0–14.0) | 2.0 (0.0–4.0) | 15% (0%–29%) | 0 (0–0) | 13 (0–39) |
| single/rma | 2.7 (2.0–4.0) | 2.4 (2.0–3.0) | 1.7 (1.0–3.0) | 0.0 (0.0–0.0) | 0% (0%–0%) | 0 (0–0) | 40 (0–124) |

### multi: change vs `none` (and vs `rtk`), means

| config | cost | input tokens | output tokens | peak context | mean context | tool output in context | keywords |
|---|---|---|---|---|---|---|---|
| none | baseline | baseline | baseline | baseline | baseline | baseline | baseline |
| rma | +3.9% (+7.8%) | +1.0% (+0.6%) | +3.8% (+3.9%) | +3.2% (+4.8%) | +1.6% (+3.2%) | -2.8% (+1.0%) | +0.0% (+0.0%) |
| rtk | -3.6% (+0.0%) | +0.4% (+0.0%) | -0.1% (+0.0%) | -1.5% (+0.0%) | -1.5% (+0.0%) | -3.8% (+0.0%) | +0.0% (+0.0%) |

### multi: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | input tokens | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|
| 1 | rtk | 1.14 | 1 | 2 | 1 | 1 | 1 | 1 | 1 |
| 2 | none | 1.86 | 2 | 1 | 2 | 2 | 2 | 3 | 1 |
| 3 | rma | 2.57 | 3 | 3 | 3 | 3 | 3 | 2 | 1 |

### sessions: change vs `none` (and vs `rtk`), means

| config | cost | input tokens | output tokens | peak context | mean context | tool output in context | keywords |
|---|---|---|---|---|---|---|---|
| none | baseline | baseline | baseline | baseline | baseline | baseline | baseline |
| rma | -3.3% (-0.3%) | -9.3% (-2.1%) | +0.3% (-2.6%) | -6.4% (-0.6%) | -3.7% (+0.7%) | -13.5% (+1.7%) | +0.0% (+0.0%) |
| rtk | -3.0% (+0.0%) | -7.3% (+0.0%) | +2.9% (+0.0%) | -5.8% (+0.0%) | -4.4% (+0.0%) | -14.9% (+0.0%) | +0.0% (+0.0%) |

### sessions: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | input tokens | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|
| 1 | rma | 1.43 | 1 | 1 | 2 | 1 | 2 | 2 | 1 |
| 2 | rtk | 1.71 | 2 | 2 | 3 | 2 | 1 | 1 | 1 |
| 3 | none | 2.43 | 3 | 3 | 1 | 3 | 3 | 3 | 1 |

### single: change vs `none` (and vs `rtk`), means

| config | cost | input tokens | output tokens | peak context | mean context | tool output in context | keywords |
|---|---|---|---|---|---|---|---|
| none | baseline | baseline | baseline | baseline | baseline | baseline | baseline |
| rma | +11.9% (+4.4%) | +30.2% (+14.6%) | +20.9% (+9.0%) | +3.3% (+0.4%) | +4.0% (+2.0%) | +8.6% (-2.1%) | +4.0% (-3.7%) |
| rtk | +7.2% (+0.0%) | +13.7% (+0.0%) | +11.0% (+0.0%) | +2.9% (+0.0%) | +2.0% (+0.0%) | +11.0% (+0.0%) | +8.0% (+0.0%) |

### single: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | input tokens | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|
| 1 | none | 1.29 | 1 | 1 | 1 | 1 | 1 | 1 | 3 |
| 2 | rtk | 2.00 | 2 | 2 | 2 | 2 | 2 | 3 | 1 |
| 3 | rma | 2.71 | 3 | 3 | 3 | 3 | 3 | 2 | 2 |

### Overall rank (mean of the per-workload mean ranks)

| rank | config | score | workloads |
|---|---|---|---|
| 1 | rtk | 1.62 | 3 |
| 2 | none | 1.86 | 3 |
| 3 | rma | 2.24 | 3 |
