| workload | config | runs | cost USD | input tokens | output tokens | turns | wall s | keywords |
|---|---|---|---|---|---|---|---|---|
| multi | rma | 8 | 0.0126 (0.0112–0.0141) | 41,478 (41,242–41,705) | 2,462 (2,322–2,619) | 4.0 (4.0–4.0) | 21 (19–23) | 100% (100%–100%) |
| multi | rtk | 8 | 0.0127 (0.0118–0.0147) | 41,182 (41,049–41,530) | 2,540 (2,287–2,676) | 4.0 (4.0–4.0) | 22 (20–25) | 100% (100%–100%) |
| sessions | rma | 8 | 0.0110 (0.0092–0.0150) | 258,985 (233,265–297,019) | 4,868 (4,236–5,632) | 13.6 (12.0–15.0) | 11 (10–12) | 100% (100%–100%) |
| sessions | rtk | 8 | 0.0112 (0.0096–0.0151) | 260,648 (233,882–316,407) | 4,727 (4,224–5,002) | 13.5 (12.0–16.0) | 11 (10–12) | 96% (67%–100%) |
| single | rma | 8 | 0.0030 (0.0022–0.0045) | 70,912 (63,294–90,949) | 1,227 (1,098–1,354) | 3.2 (3.0–4.0) | 8 (7–9) | 100% (100%–100%) |
| single | rtk | 8 | 0.0029 (0.0022–0.0042) | 67,724 (62,002–96,113) | 1,219 (1,051–1,518) | 3.2 (3.0–4.0) | 8 (6–9) | 96% (67%–100%) |

| rma run | bash calls | chained | cache lookups | served | hit rate | pointer tokens saved | RTK saved tokens (matched) |
|---|---|---|---|---|---|---|---|
| multi/rma | 7.2 (6.0–9.0) | 7.2 (6.0–9.0) | 24.4 (20.0–30.0) | 3.4 (3.0–4.0) | 14% (10%–20%) | 0 (0–0) | 1,134 (499–1,883) |
| sessions/rma | 10.0 (9.0–11.0) | 9.0 (7.0–11.0) | 22.6 (20.0–25.0) | 3.8 (3.0–4.0) | 17% (14%–20%) | 0 (0–0) | 130 (39–383) |
| single/rma | 2.0 (1.0–3.0) | 1.8 (1.0–2.0) | 2.8 (0.0–4.0) | 0.0 (0.0–0.0) | 0% (0%–0%) | 0 (0–0) | 0 (0–0) |

### multi: change vs `none` (and vs `rtk`), means

| config | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|
| rma | - (-0.4%) | - (-3.8%) | - (+0.7%) | - (-3.0%) | - (+1.9%) | - (+0.2%) | - (+0.6%) | - (+0.0%) |
| rtk | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) |

### multi: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | rtk | 1.38 | 2 | 2 | 1 | 2 | 1 | 1 | 1 | 1 |
| 2 | rma | 1.50 | 1 | 1 | 2 | 1 | 2 | 2 | 2 | 1 |

### sessions: change vs `none` (and vs `rtk`), means

| config | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|
| rma | - (-2.3%) | - (-0.6%) | - (-0.6%) | - (+3.0%) | - (-3.0%) | - (-2.8%) | - (-4.8%) | - (+4.3%) |
| rtk | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) |

### sessions: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | rma | 1.12 | 1 | 1 | 1 | 2 | 1 | 1 | 1 | 1 |
| 2 | rtk | 1.88 | 2 | 2 | 2 | 1 | 2 | 2 | 2 | 2 |

### single: change vs `none` (and vs `rtk`), means

| config | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|
| rma | - (+1.4%) | - (+4.6%) | - (+4.7%) | - (+0.7%) | - (+0.6%) | - (+0.9%) | - (-1.4%) | - (+4.3%) |
| rtk | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) |

### single: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | rtk | 1.25 | 1 | 1 | 1 | 1 | 1 | 1 | 2 | 2 |
| 2 | rma | 1.75 | 2 | 2 | 2 | 2 | 2 | 2 | 1 | 1 |

### Overall rank (mean of the per-workload mean ranks)

| rank | config | score | workloads |
|---|---|---|---|
| 1 | rma | 1.46 | 3 |
| 2 | rtk | 1.50 | 3 |
