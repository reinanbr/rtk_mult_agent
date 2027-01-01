# Tarefa: o que ficou aberto depois da v0.2.25

Você trabalha no repositório `rtk_mult_agent` (Rust, base v0.2.25), junto com outro agente: um é o Claude Code, o outro é o Codex. Leia este arquivo inteiro antes de editar. Ele substitui o `prompt2.md`, já executado e fora do repositório.

**Regra principal:** correção vem antes de velocidade. Um acerto de cache errado é pior que um lento. Negação, falha aberta e invalidação continuam iguais.

**Defeito ou hipótese.** Cada item abaixo diz o que é:

- **Defeito:** está demonstrado. Escreva primeiro o teste que falha, depois corrija.
- **Lacuna:** o código parece certo, mas nada o protege ou confirma. Entregue o teste ou a evidência.
- **Hipótese:** faltam medições para confirmar. Meça antes de mudar código. Se não se confirmar, registre o número e feche o item sem mexer em nada. Isso conta como pronto.

---

## 1. Itens, em ordem

### A. Aviso de falha tardia sem teste no motor (lacuna)

- **O que é:** se a CLI responde e depois sai com erro, o turno seguinte retoma a sessão e mostra "agent CLI failed after answering". Os testes param em `Turn::before_resume`; nenhum cobre o trecho de `Engine` que emite `Event::Notice`. Foi conferido só à mão.
- **Arquivos:** `crates/rma-collab/src/engine.rs` (chamada de `before_resume`), `crates/rma-collab/tests/engine.rs`.
- **Reproduzir:** retire o `emit` do aviso; todos os testes continuam passando.
- **Cuidado:** o `Mock` dos testes não passa por `run_process`. Será preciso uma CLI falsa de verdade, como a `stand_in` de `adapter.rs`.
- **Pronto quando:** um teste falha sem o `emit` e passa com ele, também quando a retomada perde a sessão: um aviso só e a resposta do turno.

### B. Largura de emoji (defeito)

- **O que é:** o painel soma a largura de cada caractere, mas `cut()` decide com a largura da cadeia inteira. Os dois discordam (`unicode-width` 0.2.3):

| Texto | Soma por caractere | Cadeia inteira |
|---|---|---|
| 👨‍👩‍👧 | 6 | 2 |
| 👍🏽 | 4 | 2 |
| ❤️ | 1 | 2 |
| 1️⃣ | 1 | 2 |

- ❤️ e 1️⃣ são os casos piores: o painel reserva menos do que muitos terminais usam, e a linha pode passar da borda.
- **Arquivos:** `crates/rma-cli/src/chat/render.rs` (`cells`, `lay`), `chat/screen.rs` (`layout`, `cut`, `clip`), `chat/live.rs`, `markdown.rs`.
- **Reproduzir:** teste com `vt100` e cada texto da tabela encostado na borda, no rascunho e no texto de um agente. Terminais discordam entre si: o `vt100` é só um deles.
- **Pronto quando:** uma função só mede a largura em todos esses lugares; nenhum caso passa da borda nem deixa o cursor fora do lugar no teste; o cursor não para no meio de um emoji; `tui-bench.py --check` passa. Se a correção pedir dependência nova, justifique (`unicode-segmentation` já está no `Cargo.lock`).

### C. Redimensionar com um agente trabalhando (lacuna)

- **O que é:** `tui-bench.py --check` só redimensiona com o chat parado.
- **Arquivos:** `scripts/tui-bench.py`, `scripts/test-tui-bench.py`.
- **Pronto quando:** uma fase redimensiona durante `SILENT` ou `STEPS`, exige painel e rascunho na largura nova sem outra tecla, e uma regressão simulada faz o comando sair com 1.
- **Cuidado:** em sandbox que recusa `send()`, o chat não recebe o aviso de redimensionamento. O `--check` diz isso; rode fora dela.

### D. Formatos do Codex não confirmados (lacuna)

- **O que é:** `codex()` em `crates/rma-collab/src/adapter/events.rs` trata `reasoning`, `mcp_tool_call`, `web_search`, `todo_list` e `plan`, mas nenhuma amostra real desses tipos foi vista com o codex-cli 0.180.0. O código é uma suposição.
- **Reproduzir:** `codex exec --ephemeral --json` com prompts mínimos, um por tipo. Cada um gasta da conta do usuário: informe o número de execuções, obtenha autorização antes de gastar e pare se o tipo não aparecer em duas tentativas.
- **Pronto quando:** cada tipo tem amostra real, sem dados pessoais, em `tests/fixtures/activity/codex.jsonl` e um teste que confere o que o painel mostra; ou está marcado como não observado, com versão e prompt, em `docs/VERIFIED_ASSUMPTIONS.md` §8. Não apague o tratamento de um tipo só por não tê-lo visto.

### E. Primeira execução em repositório grande (hipótese)

- **O que se sabe:** com 20.000 arquivos, repetir pelo `rma` é cerca de duas vezes mais rápido que o RTK (seção 2). A primeira execução, numa única amostra, foi cerca de duas vezes mais lenta: `grep` 107 ms contra 56, `git status` 62 contra 27. A de `git status` inclui abrir o `rmad`.
- **O que falta saber:** se isso se repete, e quanto vem da chave antes, da conferência depois e do `rmad`. Nada foi medido com muitos arquivos alterados, com submódulos nem fora do cache de disco.
- **Arquivos:** `scripts/perf-bench.sh` (acrescente o caso grande), `crates/rma-core/src/cachekey.rs`, `crates/rma-hook/src/exec.rs`.
- **Pronto quando:** o script dá mediana e p95 da primeira execução, com o `rmad` já aberto e pelo menos 30 amostras, limpo e com 50 arquivos alterados. Só otimize se o custo se confirmar, sem perder a conferência posterior à execução. Mudou algo: teste com arquivo alterado durante a execução, troca de branch, worktree e submódulo.

### F. `grep` repetido: vale em tokens? (hipótese)

- **O que se sabe:** em tempo, ganha nos dois tamanhos medidos. Em bytes, a repetição curta ("output unchanged") tem 188 bytes contra 6.248 na busca grande, mas 60 contra 18 na minúscula. A repetição seguinte devolve a saída inteira mais o cabeçalho (6.290).
- **O que falta saber:** com que frequência um agente repete a mesma busca, e se o aviso curto o faz pedir tudo de novo, o que anularia o ganho.
- **Arquivos:** `crates/rma-hook/src/exec.rs` (`render_hit`), `crates/rma-daemon/src/cache.rs`. Dados: `rma gain` e o registro local, só contagens.
- **Pronto quando:** há uma contagem real de repetições e do que veio depois delas. Não mandar o aviso quando ele é maior que a saída é uma mudança pequena e pode ser feita com teste. Qualquer outra mudança de comportamento segue a regra de A/B de `docs/NEXT_STEPS.md`.

### G. Rajada de eventos (hipótese)

- **O que é:** o canal de `interactive()` em `crates/rma-cli/src/chat.rs` não tem limite. Se um agente emitir mais rápido do que o chat trata, a memória e o atraso das teclas podem crescer. Ninguém viu isso acontecer.
- **Reproduzir:** CLI falsa que emite 50.000 eventos sem pausa (texto e ferramentas), com teclas digitadas no meio. Meça o pico de memória (`VmHWM` em `/proc/<pid>/status`) e o tempo entre a tecla e o quadro.
- **Pronto quando:** os números estão registrados. Proposta de limite para agir: mais de 50 MB acima do chat parado, ou tecla com p95 acima de 100 ms. Se agir, só textos parciais e saídas podem ser descartados ou juntados; mensagem, pergunta de permissão, fim de ferramenta e fim de turno, nunca. Não ponha limite de tempo no CI.

### H. Conferência visual (só o usuário faz)

Entregue esta lista ao usuário e não diga que foi testado se ele não confirmou. Em GNOME Terminal, terminal do VS Code e tmux:

1. Selecione texto do histórico com um agente trabalhando por 30 s. A seleção continua?
2. Digite uma frase longa enquanto ele trabalha. Algo pisca?
3. Mude a largura da janela com um agente trabalhando. O painel volta inteiro?
4. Escreva 👨‍👩‍👧, ❤️ e 1️⃣ no rascunho, perto da borda. A caixa continua alinhada?

Se a atualização de 1 s desfizer a seleção em algum terminal, reduza as linhas tocadas ou pause o relógio.

---

## 2. Referência de velocidade (2027-01-01)

Release, Linux, Intel i5-12450H, RTK **1.3.0**, mediana em ms. Substitui a tabela do `prompt2.md`, que usava o RTK 0.49.0: não compare as duas. Refaça na sua máquina e compare diferenças, não valores absolutos.

| Operação | RTK | rma v0.2.23 | rma v0.2.25 (antes do lançamento) |
|---|---|---|---|
| `--version` | 1,6 | 1,3 | 1,2 |
| Hook, comando sem reescrita | 6,7 | 9,1 | 8,9 |
| Hook, `git status` | 14,0 | 17,2 | 16,5 |
| `git status` repetido, 1 arquivo | 9,9 | 6,3 | 3,4 |
| `grep` repetido, 1 arquivo | 8,2 | 5,8 | 5,9 |
| `git status` repetido, 20.000 arquivos | 27,9 | 15,9 | 12,4 |
| `grep` repetido, 20.000 arquivos, 1.000 resultados | 55,1 | 27,2 | 26,9 |

- **O hook está fechado:** a meta era não piorar mais de 15% ou 2 ms, e ele não piorou. Seu custo próprio, descontado o RTK, é de cerca de 2,2 a 2,5 ms, dentro dos 5 ms de `docs/ARCHITECTURE.md`. Não há trabalho pendente nele; só não o piore.
- **Método:** hook e 20.000 arquivos com as três versões intercaladas (100 e 60 execuções); o resto com `scripts/perf-bench.sh` (100 execuções).
- **Duas armadilhas:** o `rma` procura o `rmad` ao seu lado e depois no `PATH`; sem ele não há cache, e a falha é silenciosa. Compile os dois: `cargo build --release --bin rma --bin rmad`. E não use o `rma` instalado como base de uma versão antiga: confira o que ele contém, ou compile o commit.

---

## 3. Divisão entre os dois agentes

Os dois usam os mesmos arquivos. Ninguém edita arquivo do outro sem combinar.

| Itens | Quem faz | Quem revisa |
|---|---|---|
| B, C, G: `rma-cli` e `scripts/tui-bench.py` [parallel] | Claude | Codex |
| A, D: `rma-collab` e fixtures [parallel] | Codex | Claude |
| E, F: `rma-core`, `rma-hook`, `rma-daemon`, `perf-bench.sh`, depois de A e D | Codex | Claude |
| H: entregar a lista e registrar a resposta | Claude | usuário |

- Quem revisa roda os testes e procura um caso que quebre, em vez de só ler. Ninguém aprova o próprio trabalho.
- Não meça tempo enquanto o outro compila.
- Discordância: cada um dá um argumento verificável (teste ou medição). Se continuar, pergunte ao usuário.
- Se só um agente estiver disponível, siga a ordem e diga que não houve revisão cruzada.

## 4. Pronto quando

Cada item tem o seu critério acima. No fim, com tudo junto e fora de sandbox:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python3 scripts/test-tui-bench.py
cargo build -p rtk-mult-agent --bin rma && python3 scripts/tui-bench.py target/debug/rma --check
```

Se `hook_passthrough` falhar com "daemon did not start", veja o `TMPDIR`: um caminho longo, como o que o `rma chat` dá aos agentes, não cabe no endereço de um socket. Use um curto, fora de `/tmp`.

Nenhum tempo da seção 2 pode piorar mais de 15% ou 2 ms, medido com as duas versões na mesma máquina. Se só der para cumprir perdendo uma garantia, pare e mostre os números.

## 5. Limites

- Código, comentários, mensagens e documentação em inglês, no estilo do projeto: curtos, explicando o porquê. Fale com o usuário em português.
- `unsafe` é negado no workspace; há uma exceção justificada em `run_process`. Não crie outra. Rust mínimo 1.89.
- Não quebre: modo sem terminal, `--json`, `rma mcp`, perguntas de permissão, retomada após terminal fechado, `NO_COLOR`.
- Não enfraqueça nem apague teste para passar. Se um teste antigo estiver errado, explique.
- Não mude os prompts enviados aos agentes. Se for inevitável, siga a regra de A/B de `docs/NEXT_STEPS.md`.
- Registre o que mudar em `CHANGELOG.md` (`[Unreleased]`) e o que medir em `docs/NEXT_STEPS.md`.
- **Não** faça commit, push, tag, mudança de versão nem publicação, e não apague arquivos que não criou, sem o usuário pedir.

**Ao terminar, relate:** cada item como corrigido, coberto, medido e fechado, ou aberto; os números; o que não foi verificado; e a lista do item H.
