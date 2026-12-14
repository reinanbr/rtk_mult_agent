| workload | config | runs | cost USD | input tokens | output tokens | turns | wall s | keywords |
|---|---|---|---|---|---|---|---|---|
| multi | none | 8 | 0.0139 (0.0123–0.0151) | 41,208 (40,800–41,588) | 2,512 (2,103–2,890) | 4.0 (4.0–4.0) | 22 (20–24) | 100% (100%–100%) |
| multi | rma | 8 | 0.0135 (0.0125–0.0148) | 41,593 (41,449–41,858) | 2,639 (2,393–2,942) | 4.0 (4.0–4.0) | 22 (20–27) | 100% (100%–100%) |
| multi | rtk | 8 | 0.0137 (0.0120–0.0147) | 41,217 (41,048–41,468) | 2,556 (2,447–2,768) | 4.0 (4.0–4.0) | 22 (19–28) | 100% (100%–100%) |
| sessions | none | 8 | 0.0137 (0.0100–0.0161) | 254,360 (236,349–281,806) | 4,617 (4,221–5,011) | 13.0 (12.0–14.0) | 10 (9–12) | 100% (100%–100%) |
| sessions | rma | 8 | 0.0137 (0.0116–0.0147) | 240,290 (203,424–293,285) | 5,160 (4,326–6,278) | 11.6 (9.0–14.0) | 11 (9–15) | 100% (100%–100%) |
| sessions | rtk | 8 | 0.0134 (0.0092–0.0149) | 249,978 (233,465–269,700) | 4,592 (4,248–5,234) | 12.5 (11.0–14.0) | 10 (10–11) | 96% (67%–100%) |
| single | none | 8 | 0.0039 (0.0031–0.0047) | 73,378 (61,835–92,826) | 1,174 (955–1,528) | 3.4 (3.0–4.0) | 7 (6–10) | 96% (67%–100%) |
| single | rma | 8 | 0.0039 (0.0032–0.0045) | 64,394 (63,172–66,580) | 1,240 (913–1,501) | 3.2 (3.0–4.0) | 8 (7–8) | 96% (67%–100%) |
| single | rtk | 8 | 0.0040 (0.0028–0.0051) | 78,335 (61,784–129,216) | 1,270 (887–1,956) | 3.9 (3.0–7.0) | 8 (6–13) | 92% (67%–100%) |

| rma run | bash calls | chained | cache lookups | served | hit rate | pointer tokens saved | RTK saved tokens (matched) |
|---|---|---|---|---|---|---|---|
| multi/rma | 7.1 (5.0–8.0) | 7.1 (5.0–8.0) | 23.9 (18.0–30.0) | 3.4 (3.0–4.0) | 15% (10%–21%) | 0 (0–0) | 517 (195–958) |
| sessions/rma | 8.2 (6.0–11.0) | 8.1 (6.0–11.0) | 22.4 (19.0–28.0) | 3.9 (3.0–4.0) | 18% (14%–21%) | 0 (0–0) | 641 (0–2,521) |
| single/rma | 1.8 (1.0–2.0) | 1.6 (0.0–2.0) | 3.2 (1.0–5.0) | 0.0 (0.0–0.0) | 0% (0%–0%) | 0 (0–0) | 45 (0–363) |

### multi: change vs `none` (and vs `rtk`), means

| config | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|
| none | baseline | baseline | baseline | baseline | baseline | baseline | baseline | baseline |
| rma | -3.0% (-1.1%) | -4.2% (-5.3%) | +0.9% (+0.9%) | +5.1% (+3.3%) | -1.1% (+1.5%) | -1.5% (+0.3%) | -10.9% (+1.3%) | +0.0% (+0.0%) |
| rtk | -1.9% (+0.0%) | +1.2% (+0.0%) | +0.0% (+0.0%) | +1.8% (+0.0%) | -2.6% (+0.0%) | -1.7% (+0.0%) | -12.1% (+0.0%) | +0.0% (+0.0%) |

### multi: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | rtk | 1.62 | 2 | 3 | 2 | 2 | 1 | 1 | 1 | 1 |
| 2 | rma | 1.88 | 1 | 1 | 3 | 3 | 2 | 2 | 2 | 1 |
| 3 | none | 2.12 | 3 | 2 | 1 | 1 | 3 | 3 | 3 | 1 |

### sessions: change vs `none` (and vs `rtk`), means

| config | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|
| none | baseline | baseline | baseline | baseline | baseline | baseline | baseline | baseline |
| rma | +0.4% (+2.2%) | -5.2% (-3.6%) | -5.5% (-3.9%) | +11.8% (+12.4%) | -7.9% (-1.2%) | -6.5% (-2.7%) | -21.3% (-6.7%) | +0.0% (+4.3%) |
| rtk | -1.7% (+0.0%) | -1.7% (+0.0%) | -1.7% (+0.0%) | -0.5% (+0.0%) | -6.8% (+0.0%) | -3.9% (+0.0%) | -15.6% (+0.0%) | -4.2% (+0.0%) |

### sessions: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | rma | 1.50 | 3 | 1 | 1 | 3 | 1 | 1 | 1 | 1 |
| 2 | rtk | 1.88 | 1 | 2 | 2 | 1 | 2 | 2 | 2 | 3 |
| 3 | none | 2.50 | 2 | 3 | 3 | 2 | 3 | 3 | 3 | 1 |

### single: change vs `none` (and vs `rtk`), means

| config | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|
| none | baseline | baseline | baseline | baseline | baseline | baseline | baseline | baseline |
| rma | +0.0% (-2.3%) | -12.0% (-17.5%) | -12.2% (-17.8%) | +5.6% (-2.3%) | -0.7% (-0.6%) | -0.8% (-0.6%) | -5.9% (-1.8%) | +0.0% (+4.5%) |
| rtk | +2.3% (+0.0%) | +6.8% (+0.0%) | +6.8% (+0.0%) | +8.1% (+0.0%) | -0.1% (+0.0%) | -0.2% (+0.0%) | -4.1% (+0.0%) | -4.3% (+0.0%) |

### single: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | rma | 1.25 | 2 | 1 | 1 | 2 | 1 | 1 | 1 | 1 |
| 2 | none | 2.00 | 1 | 2 | 2 | 1 | 3 | 3 | 3 | 1 |
| 3 | rtk | 2.62 | 3 | 3 | 3 | 3 | 2 | 2 | 2 | 3 |

### Overall rank (mean of the per-workload mean ranks)

| rank | config | score | workloads |
|---|---|---|---|
| 1 | rma | 1.54 | 3 |
| 2 | rtk | 2.04 | 3 |
| 3 | none | 2.21 | 3 |
