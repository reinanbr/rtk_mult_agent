| workload | config | runs | cost USD | input tokens | output tokens | turns | wall s | keywords |
|---|---|---|---|---|---|---|---|---|
| multi | rmaauto | 8 | 0.0150 (0.0139–0.0170) | 42,751 (42,555–42,911) | 2,785 (2,389–3,534) | 4.0 (4.0–4.0) | 26 (23–29) | 100% (100%–100%) |
| multi | rmaautoall | 8 | 0.0148 (0.0142–0.0152) | 42,742 (42,394–43,020) | 2,690 (2,551–3,022) | 4.0 (4.0–4.0) | 25 (24–27) | 100% (100%–100%) |
| pipes | rmaauto | 8 | 0.0034 (0.0030–0.0040) | 52,149 (38,339–60,621) | 1,603 (1,184–2,383) | 4.6 (4.0–5.0) | 12 (10–17) | 100% (100%–100%) |
| pipes | rmaautoall | 8 | 0.0033 (0.0028–0.0038) | 51,714 (38,697–79,994) | 1,540 (1,067–2,101) | 4.1 (2.0–6.0) | 13 (7–19) | 100% (100%–100%) |

| rma run | bash calls | chained | cache lookups | served | hit rate | pointer tokens saved | RTK saved tokens (matched) |
|---|---|---|---|---|---|---|---|
| multi/rmaauto | 7.6 (6.0–9.0) | 7.6 (6.0–9.0) | 25.5 (19.0–30.0) | 3.5 (3.0–4.0) | 14% (10%–21%) | 0 (0–0) | 916 (268–1,703) |
| multi/rmaautoall | 8.4 (8.0–9.0) | 8.4 (8.0–9.0) | 27.4 (25.0–30.0) | 3.8 (3.0–4.0) | 14% (10%–16%) | 0 (0–0) | 689 (0–1,911) |
| pipes/rmaauto | 3.6 (3.0–4.0) | 3.6 (3.0–4.0) | 1.9 (1.0–3.0) | 0.0 (0.0–0.0) | 0% (0%–0%) | 0 (0–0) | 73 (0–357) |
| pipes/rmaautoall | 3.1 (1.0–5.0) | 3.1 (1.0–5.0) | 1.5 (0.0–3.0) | 0.0 (0.0–0.0) | 0% (0%–0%) | 0 (0–0) | 27 (0–117) |

### multi: change vs `none` (and vs `rtk`), means

| config | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|
| rmaauto | - (-) | - (-) | - (-) | - (-) | - (-) | - (-) | - (-) | - (-) |
| rmaautoall | - (-) | - (-) | - (-) | - (-) | - (-) | - (-) | - (-) | - (-) |

### multi: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | rmaautoall | 1.25 | 1 | 2 | 1 | 1 | 2 | 1 | 1 | 1 |
| 2 | rmaauto | 1.62 | 2 | 1 | 2 | 2 | 1 | 2 | 2 | 1 |

### pipes: change vs `none` (and vs `rtk`), means

| config | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|
| rmaauto | - (-) | - (-) | - (-) | - (-) | - (-) | - (-) | - (-) | - (-) |
| rmaautoall | - (-) | - (-) | - (-) | - (-) | - (-) | - (-) | - (-) | - (-) |

### pipes: rank (1 = best; mean rank over the metrics above)

| rank | config | mean rank | cost | tokens, all agents | input tokens (main) | output tokens | peak context | mean context | tool output in context | answer keywords |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | rmaautoall | 1.00 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 |
| 2 | rmaauto | 1.88 | 2 | 2 | 2 | 2 | 2 | 2 | 2 | 1 |

### Overall rank (mean of the per-workload mean ranks)

| rank | config | score | workloads |
|---|---|---|---|
| 1 | rmaautoall | 1.12 | 2 |
| 2 | rmaauto | 1.75 | 2 |
