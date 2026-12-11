| workload | config | runs | cost USD | input tokens | output tokens | turns | wall s | keywords |
|---|---|---|---|---|---|---|---|---|
| repos | none | 3 | 0.0135 (0.0123–0.0144) | 274,776 (243,839–321,888) | 6,379 (6,055–6,764) | 15.7 (15.0–17.0) | 14 (13–16) | 100% (100%–100%) |
| repos | rma | 3 | 0.0138 (0.0127–0.0153) | 307,288 (267,999–362,445) | 6,621 (5,923–7,724) | 17.3 (16.0–20.0) | 16 (14–19) | 100% (100%–100%) |
| repos | rtk | 3 | 0.0144 (0.0132–0.0151) | 323,497 (267,209–363,013) | 7,303 (6,762–7,733) | 17.0 (14.0–19.0) | 19 (15–21) | 100% (100%–100%) |

| rma run | bash calls | chained | cache lookups | served | hit rate | pointer tokens saved | RTK saved tokens (matched) |
|---|---|---|---|---|---|---|---|
| repos/rma | 13.3 (12.0–16.0) | 11.3 (11.0–12.0) | 9.0 (6.0–12.0) | 0.3 (0.0–1.0) | 3% (0%–8%) | 0 (0–0) | 70 (0–203) |

Dependency reads (commands on the anyhow sources), repos workload only:

| rma run | dependency calls | cache lookups | served | hit rate |
|---|---|---|---|---|
| repos/rma | 3.0 (3.0–3.0) | 5.3 (3.0–8.0) | 0.3 (0.0–1.0) | 4% (0%–12%) |
