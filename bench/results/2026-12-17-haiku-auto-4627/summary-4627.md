# rtk-ai/rtk#4627 A/B: A = rmaauto, B = rmaautoall

## multi (n = 8 / 8, errors 0)

| metric | A mean | B mean | B - A | Welch t |
|---|---|---|---|---|
| classifier_reqs | 0.000 | 0.000 | +0.000 | +0.00 |
| cls_rewritten | 0.000 | 0.000 | +0.000 | +0.00 |
| cls_sibling | 0.000 | 0.000 | +0.000 | +0.00 |
| classifier_s | 0.000 | 0.000 | +0.000 | +0.00 |
| classifier_kchars | 0.000 | 0.000 | +0.000 | +0.00 |
| cost_usd | 0.015 | 0.015 | -0.000 | -0.69 |
| wall_s | 25.653 | 25.291 | -0.362 | -0.40 |
| turns | 4.000 | 4.000 | +0.000 | +0.00 |
| rtk_saved_tok | 916.000 | 688.625 | -227.375 | -0.86 |
| cache_served | 2.000 | 2.250 | +0.250 | +1.53 |
| unrewritten | 0.250 | 0.000 | -0.250 | -1.53 |

## pipes (n = 8 / 8, errors 0)

| metric | A mean | B mean | B - A | Welch t |
|---|---|---|---|---|
| classifier_reqs | 1.500 | 1.625 | +0.125 | +0.30 |
| cls_rewritten | 0.000 | 0.125 | +0.125 | +1.00 |
| cls_sibling | 1.500 | 1.500 | +0.000 | +0.00 |
| classifier_s | 2.564 | 3.337 | +0.773 | +0.77 |
| classifier_kchars | 212.896 | 230.665 | +17.769 | +0.30 |
| cost_usd | 0.003 | 0.003 | -0.000 | -0.54 |
| wall_s | 12.292 | 12.649 | +0.356 | +0.24 |
| turns | 4.625 | 4.125 | -0.500 | -1.05 |
| rtk_saved_tok | 72.625 | 26.625 | -46.000 | -0.93 |
| cache_served | 0.000 | 0.000 | +0.000 | +0.00 |
| unrewritten | 0.000 | 0.000 | +0.000 | +0.00 |

