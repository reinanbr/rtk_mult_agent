| workload | config | runs | cost USD | input tokens | output tokens | turns | wall s | keywords |
|---|---|---|---|---|---|---|---|---|
| multi | rma | 8 | 0.0142 (0.0128–0.0161) | 41,584 (41,319–42,155) | 2,659 (2,492–2,816) | 4.0 (4.0–4.0) | 24 (20–32) | 100% (100%–100%) |
| multi | rmanoguide | 8 | 0.0153 (0.0142–0.0168) | 41,787 (41,544–42,236) | 2,850 (2,496–3,939) | 4.0 (4.0–4.0) | 27 (22–32) | 100% (100%–100%) |
| multi | rtk | 8 | 0.0143 (0.0130–0.0164) | 41,317 (41,064–41,819) | 2,666 (2,451–2,852) | 4.0 (4.0–4.0) | 23 (21–26) | 100% (100%–100%) |
| sessions | rma | 8 | 0.0143 (0.0135–0.0155) | 252,245 (233,039–267,265) | 4,880 (4,178–5,494) | 11.5 (11.0–12.0) | 11 (10–14) | 100% (100%–100%) |
| sessions | rmanoguide | 8 | 0.0136 (0.0129–0.0146) | 231,028 (203,142–261,805) | 4,669 (4,287–4,855) | 12.9 (11.0–15.0) | 10 (10–11) | 100% (100%–100%) |
| sessions | rtk | 8 | 0.0138 (0.0130–0.0154) | 249,144 (204,530–313,909) | 4,571 (3,973–5,610) | 12.5 (11.0–16.0) | 11 (9–15) | 100% (100%–100%) |
| single | rma | 8 | 0.0042 (0.0038–0.0048) | 68,652 (64,123–86,904) | 1,190 (987–1,402) | 3.2 (3.0–4.0) | 8 (7–9) | 100% (100%–100%) |
| single | rmanoguide | 8 | 0.0043 (0.0038–0.0051) | 78,458 (63,688–117,966) | 1,335 (1,119–1,706) | 3.5 (3.0–5.0) | 9 (8–10) | 100% (100%–100%) |
| single | rtk | 8 | 0.0044 (0.0036–0.0057) | 74,666 (61,514–142,809) | 1,408 (1,068–2,158) | 3.6 (3.0–7.0) | 8 (7–13) | 96% (67%–100%) |

| rma run | bash calls | chained | cache lookups | served | hit rate | pointer tokens saved | RTK saved tokens (matched) |
|---|---|---|---|---|---|---|---|
| multi/rma | 7.5 (6.0–10.0) | 7.5 (6.0–10.0) | 25.0 (21.0–31.0) | 3.6 (3.0–4.0) | 15% (10%–19%) | 0 (0–0) | 749 (386–1,261) |
| multi/rmanoguide | 9.2 (8.0–11.0) | 9.1 (8.0–11.0) | 27.6 (25.0–30.0) | 4.0 (3.0–5.0) | 15% (12%–20%) | 0 (0–0) | 419 (39–670) |
| sessions/rma | 8.4 (8.0–9.0) | 8.2 (7.0–9.0) | 22.5 (20.0–25.0) | 3.9 (3.0–4.0) | 17% (12%–20%) | 0 (0–0) | 232 (0–1,055) |
| sessions/rmanoguide | 9.4 (8.0–11.0) | 8.5 (7.0–10.0) | 21.1 (16.0–24.0) | 3.8 (3.0–4.0) | 18% (13%–25%) | 0 (0–0) | 405 (39–1,938) |
| single/rma | 1.4 (0.0–2.0) | 1.2 (0.0–2.0) | 1.9 (0.0–4.0) | 0.0 (0.0–0.0) | 0% (0%–0%) | 0 (0–0) | 0 (0–0) |
| single/rmanoguide | 2.1 (0.0–4.0) | 2.0 (0.0–3.0) | 3.5 (0.0–6.0) | 0.0 (0.0–0.0) | 0% (0%–0%) | 0 (0–0) | 31 (0–138) |

### multi: change vs `none` (and vs `rtk`), means

| config | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|
| rma | - (-0.3%) | - (-4.3%) | - (+0.6%) | - (-0.2%) | - (+3.7%) | - (+1.0%) | - (-0.5%) | - (+0.0%) |
| rmanoguide | - (+7.3%) | - (+5.1%) | - (+1.1%) | - (+6.9%) | - (+4.8%) | - (+1.1%) | - (+2.8%) | - (+0.0%) |
| rtk | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) |

### multi: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | rma | 1.38 | 1 | 1 | 2 | 1 | 2 | 2 | 1 | 1 |
| 2 | rtk | 1.50 | 2 | 2 | 1 | 2 | 1 | 1 | 2 | 1 |
| 3 | rmanoguide | 2.75 | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 1 |

### sessions: change vs `none` (and vs `rtk`), means

| config | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|
| rma | - (+3.3%) | - (+1.3%) | - (+1.2%) | - (+6.8%) | - (+2.1%) | - (+1.4%) | - (+6.4%) | - (+0.0%) |
| rmanoguide | - (-1.7%) | - (-7.1%) | - (-7.3%) | - (+2.2%) | - (-0.3%) | - (-0.2%) | - (-2.9%) | - (+0.0%) |
| rtk | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) |

### sessions: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | rmanoguide | 1.12 | 1 | 1 | 1 | 2 | 1 | 1 | 1 | 1 |
| 2 | rtk | 1.75 | 2 | 2 | 2 | 1 | 2 | 2 | 2 | 1 |
| 3 | rma | 2.75 | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 1 |

### single: change vs `none` (and vs `rtk`), means

| config | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|
| rma | - (-5.0%) | - (-8.2%) | - (-8.1%) | - (-15.5%) | - (-1.1%) | - (+0.3%) | - (-5.4%) | - (+4.3%) |
| rmanoguide | - (-2.1%) | - (+4.9%) | - (+5.1%) | - (-5.2%) | - (-1.9%) | - (+1.8%) | - (-9.5%) | - (+4.3%) |
| rtk | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) | - (+0.0%) |

### single: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | rma | 1.38 | 1 | 1 | 1 | 1 | 2 | 2 | 2 | 1 |
| 2 | rmanoguide | 2.00 | 2 | 3 | 3 | 2 | 1 | 3 | 1 | 1 |
| 3 | rtk | 2.50 | 3 | 2 | 2 | 3 | 3 | 1 | 3 | 3 |

### Overall rank (mean of the per-workload mean ranks)

| rank | config | score | workloads |
|---|---|---|---|
| 1 | rma | 1.83 | 3 |
| 2 | rtk | 1.92 | 3 |
| 3 | rmanoguide | 1.96 | 3 |
