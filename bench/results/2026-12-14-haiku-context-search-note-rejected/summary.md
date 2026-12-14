| workload | config | runs | cost USD | input tokens | output tokens | turns | wall s | keywords |
|---|---|---|---|---|---|---|---|---|
| multi | rma | 6 | 0.0150 (0.0143–0.0157) | 41,534 (41,278–41,918) | 2,603 (2,402–2,927) | 4.0 (4.0–4.0) | 23 (20–27) | 100% (100%–100%) |
| multi | rtk | 6 | 0.0139 (0.0134–0.0142) | 41,159 (41,012–41,437) | 2,520 (2,406–2,742) | 4.0 (4.0–4.0) | 22 (20–23) | 100% (100%–100%) |
| sessions | rma | 5 | 0.0140 (0.0137–0.0145) | 243,013 (232,225–261,850) | 4,674 (4,414–4,879) | 13.0 (12.0–14.0) | 11 (10–11) | 100% (100%–100%) |
| sessions | rtk | 6 | 0.0148 (0.0138–0.0155) | 265,781 (235,092–314,921) | 4,704 (4,393–5,089) | 13.7 (12.0–15.0) | 11 (10–15) | 100% (100%–100%) |
| single | rma | 6 | 0.0042 (0.0039–0.0045) | 76,986 (64,186–90,799) | 1,329 (1,164–1,491) | 3.7 (3.0–5.0) | 8 (7–9) | 100% (100%–100%) |
| single | rtk | 6 | 0.0042 (0.0041–0.0044) | 69,258 (63,948–87,413) | 1,249 (1,018–1,483) | 3.3 (3.0–5.0) | 8 (7–9) | 100% (100%–100%) |

| rma run | bash calls | chained | cache lookups | served | hit rate | pointer tokens saved | RTK saved tokens (matched) |
|---|---|---|---|---|---|---|---|
| multi/rma | 7.8 (6.0–9.0) | 7.7 (6.0–9.0) | 21.3 (14.0–26.0) | 3.8 (3.0–4.0) | 19% (15%–29%) | 0 (0–0) | 7,826 (0–17,417) |
| sessions/rma | 10.0 (9.0–11.0) | 8.8 (8.0–10.0) | 20.6 (19.0–21.0) | 3.8 (3.0–4.0) | 18% (16%–19%) | 0 (0–0) | 104 (39–156) |
| single/rma | 2.0 (0.0–3.0) | 1.8 (0.0–3.0) | 2.8 (0.0–4.0) | 0.0 (0.0–0.0) | 0% (0%–0%) | 0 (0–0) | 13 (0–80) |

### multi: change vs `none` (and vs `rtk`), means

| config | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|
| rma | - (+7.6%) | - (+2.3%) | - (+0.9%) | - (+3.3%) | - (+8.9%) | - (+7.5%) | - (+25.1%) | - (+0.0%) |
| rtk | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) |

### multi: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | rtk | 1.00 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 |
| 2 | rma | 1.88 | 2 | 2 | 2 | 2 | 2 | 2 | 2 | 1 |

### sessions: change vs `none` (and vs `rtk`), means

| config | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|
| rma | - (-5.0%) | - (-8.4%) | - (-8.6%) | - (-0.6%) | - (-2.2%) | - (-3.2%) | - (-9.0%) | - (+0.0%) |
| rtk | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) |

### sessions: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | rma | 1.00 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 |
| 2 | rtk | 1.88 | 2 | 2 | 2 | 2 | 2 | 2 | 2 | 1 |

### single: change vs `none` (and vs `rtk`), means

| config | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|
| rma | - (+0.1%) | - (+11.1%) | - (+11.2%) | - (+6.4%) | - (-2.3%) | - (+0.4%) | - (-12.7%) | - (+0.0%) |
| rtk | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) |

### single: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | rtk | 1.25 | 1 | 1 | 1 | 1 | 2 | 1 | 2 | 1 |
| 2 | rma | 1.62 | 2 | 2 | 2 | 2 | 1 | 2 | 1 | 1 |

### Overall rank (mean of the per-workload mean ranks)

| rank | config | score | workloads |
|---|---|---|---|
| 1 | rtk | 1.38 | 3 |
| 2 | rma | 1.50 | 3 |
