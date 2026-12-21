# Foco / atencao — EXPERIMENTAL (v1.7.0)

> **Status: EXPERIMENTAL.** A feature pode mudar ou sair em release minor.
> Este documento e o contrato completo (escrita, leitura, pertinencia) e o
> instrumento de avaliacao. Graduacao acontece em **1.8.0**.

## Hipotese

**Foco != ranking.** Um agente que retoma uma sessao precisa saber *o que olhar
agora*. O ranking do `recall` responde "o que e' relevante para esta query" — um
eixo diferente. Tentar resolver foco com score de relevancia (ou com
`importance`) mistura os dois e produz duas falhas conhecidas: memoria importante
que nao exige acao agora aparece no topo, e pendencia trivial que bloqueia a
entrega nao aparece.

Aposta: uma **side-table** de foco, escrita pelo host no momento em que o foco
nasce, resolve isso em **uma chamada** (`op=attention`) sem tocar no recall, sem
reordenar nada e sem estado no host.

## Rubrica (quando marcar)

A classe vem da **consequencia para a proxima acao**, nunca da importancia do
tema. Sem evidencia -> nao marcar. Quem fecha e' o **host** (`ack`).

| classe | usar quando | NAO usar quando | TTL default |
|---|---|---|---|
| `critical` | bloqueia a tarefa, risco de perda/seguranca; resolver/escalar antes de seguir | e' so um tema importante | sem prazo (ate o `ack`) |
| `urgent` | acao esperada **nesta sessao**; adiar gera retrabalho | pode esperar a proxima sessao | 24h |
| `verify` | afirmacao/premissa a conferir ("feito?", "correto?") antes de reutilizar | ja foi testado e registrado | 72h |
| `watch` | acompanhar sem acao; reavaliar quando reaparecer | ja exige acao agora (use `urgent`) | 7d |

`attention` != `importance` != `confidence`: sao eixos independentes, e o core
nao deriva um do outro.

## Contrato

### Escrita

- `remember(..., attention="critical|urgent|verify|watch", attention_ttl_ms?, attention_reason?)`
  — aplica a cada key efetivamente escrita (single e `memories[]`).
  `attention_ttl_ms`/`attention_reason` sem `attention` = erro.
- `curate op=set_attention {key, class, ttl_ms?|due_at?, reason?, now?}` ->
  `{key, class, due_at, set_tick, reason}`.
- `curate op=ack_attention {key, now?, note?}` -> `{key, class, ack_tick,
  state:"acknowledged"}` (idempotente: devolve o `ack_tick` existente).
- `key` e' a storage key completa (`md/L4/...`); camadas RAM (`L0`/`L1`) sao
  recusadas (o foco precisa sobreviver ao restart).

### Leitura

- `curate op=attention {now?, class?, include_acknowledged?, limit?}` ->
  `{experimental:true, now, counts:{critical,urgent,verify,watch,overdue},
  items:[{key,class,state,set_tick,due_at,due_in_ms,ack_tick,reason}]}`.
- Ordem: `critical > urgent > verify > watch`; depois `due_at` asc (0 = sem
  prazo, por ultimo); depois `key` asc. `limit=0` devolve so as contagens.
- `health(view=attention)` -> `{experimental:true, counts,
  oldest_overdue_key, oldest_overdue_ms}` (sem `items`, barato).
- `explain(full=true)` ecoa `attention` quando existe.
- `nsgdb://session.next_actions` inclui `{action:"curate", args:{op:"attention",
  now}, why:"N abertos, M vencidos"}` quando `N>0`.

### Estado (derivado, nunca persistido)

`ack_tick != 0` -> `acknowledged`; senao `due_at != 0 && now >= due_at` ->
`overdue`; senao `open`. Nao existe job de expiracao: nada e' escrito na
leitura, entao nao ha escrita concorrente nem perda de idempotencia.

### Sucessao (`supersede`) — heranca em overlay

Quando `old` tem atencao ABERTA (`ack_tick == 0`) e `supersede(old, new)`
liga a sucessora, a pendencia migra para `new` na side-table (overlay com
prazo): copia `class`, `set_tick`, `due_at` e `reason` com `ack_tick = 0`.
O registro de `old` e' fechado no mesmo passo (`ack_tick` = tick local
corrente), entao nunca ha dois registros abertos para a mesma pendencia.
`old` continua existindo como `Superseded` (historico) e NADA e' apagado;
nao se usa `set_ttl` fisico. Se `new` ja tem atencao aberta, ela prevalece
(e o registro de `old` ainda fecha). Atencao ja ackada em `old` nao e'
herdada.

### Wire (`ATN1`)

`sys/attention/<storage_key>`, header de 32B:
`"ATN1"` | ver u8=1 | class u8 (0=watch,1=verify,2=urgent,3=critical) |
set_tick u64le | due_at u64le (0=sem prazo) | ack_tick u64le (0=aberto) |
reason_len u16le | reason UTF-8 (<=512B). Decode rejeita magic/ver/len/UTF-8
invalidos. Side-table e' o mecanismo de extensao (ADR-0004): **sem MDM1 v9** e
sem migracao.

## Nao-objetivos e limites

- `recall` **nao** ordena nem filtra por atencao. Teste pina a ordem
  byte-identica antes/depois de marcar.
- A side-table e' **local ao no** (como triggers): fora do `export_delta`.
  Replicacao so em 1.8.0 se houver demanda real.
- O core nao executa nada: nao agenda, nao notifica, nao decide. Ele armazena e
  reporta; o host e' quem age e quem fecha.

## Como avaliar

`cargo run --example attention_eval` (release opcional; deterministico, InMemory,
relogio fixo). Ele mede:

- `marks/session` — quantas marcacoes uma sessao produz;
- acerto de classe vs rubrica da fixture (>=4/5 para PASS);
- `ack_rate` dentro do TTL e `stale_after_ack` (tem que ser 0);
- `stale_after_ttl` (o TTL precisa produzir `overdue` sem escrita);
- **calls-to-focus**: 1 `op=attention` contra N leituras ad-hoc;
- invariante: a ordem do `recall` nao muda ao marcar.

Uma IA avaliando a viabilidade deve rodar o eval, ler a rubrica e responder:
(a) as classes propostas cobrem as decisoes reais do host? (b) o custo de marcar
(1 write por foco) se paga contra o custo de reencontrar o foco? (c) `ack` e'
natural no fluxo do host ou vira esquecimento?

## Graduacao e remocao

Em **1.8.0**: promove a estavel se o eval continuar PASS e o `ack_rate` no uso
real for >=80%; caso contrario, `docs/negative-results.md` registra o resultado
e a feature **sai** (experimental pode sair em minor, declarado aqui e no
schema). Nenhuma promocao sem numero.
