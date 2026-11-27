# Itch.io

> **App não oficial. Sem vínculo com o itch.io.** Unofficial app; not
> affiliated with itch.io.
>
> **Precisa do archr-launcher com a API 4 de módulos** (apps no carrossel,
> em desenvolvimento). Launchers com a API 3 recusam o módulo.

Módulo oficial do archr-launcher (API 4, binário aarch64 em Rust, daemon).
Um item **Itch.io** no carrossel abre um catálogo de jogos homebrew grátis
do [itch.io](https://itch.io) para **Game Boy, Game Boy Color, Game Boy
Advance, NES, Mega Drive e PICO-8**, mais os jogos do itch.io que rodam pelo
**PortMaster**. O módulo descreve as telas em JSON; quem desenha é o
launcher, com o tema do usuário. Especificação:
`docs/superpowers/specs/2026-11-09-modulos-apps.md` no
[archr-launcher](https://github.com/archr-linux/archr-launcher).

## O que faz

- **Catálogo** com chips Todos, GB, GBC, GBA, NES, Mega Drive, PICO-8 e
  PortMaster (L/R), ordem Populares, Novos ou A-Z (X). Carrega por página:
  ao abrir, só a primeira página de cada lista do chip, intercaladas (em
  Populares cada lista dá a vez; em Novos por data; em A-Z por nome, dentro
  das páginas carregadas, porque o itch.io não ordena por nome); a página
  seguinte só quando o usuário chega perto do fim (`screen.more`), e só das
  listas cuja última página veio cheia.
- A tela aparece na hora (ao abrir e ao trocar de chip), vazia com
  "Carregando jogos…" ou com o que o cache tiver, e se enche lista a lista
  conforme cada página chega; o sinal de carregando some quando a última
  chega. Quando uma lista nova entra no meio da ordem, o que o usuário já
  viu fica no lugar (o jogo selecionado não muda) e só o resto é
  reordenado.
- **Capas** só das linhas à vista: o launcher manda `screen.visible {from,
  to}` e o módulo busca as capas de `from - 8` a `to + 16`, as visíveis
  primeiro; quando a janela muda, as buscas da janela antiga param. Capas já
  guardadas em `HOME/cache` vão junto com o item, sem pedido.
- **Busca** (SELECT) nos títulos e resumos das páginas já guardadas de cada
  lista (a primeira página de uma lista nunca carregada é buscada) e no
  catálogo do PortMaster.
- **Detalhe**: capa, capturas (L/R, uma por vez: a mostrada e a seguinte),
  autor, ano, preço (grátis, "pague quanto
  quiser" ou pago), tamanho, gênero e descrição; botões **Baixar**, **Jogar** e
  **Remover** (o launcher pergunta antes de remover). O botão **Página no
  itch.io** abre um QR (`screen.qr`) com a página do jogo; num jogo à venda
  ele vira **Comprar no celular**. Os dois só aparecem quando o launcher
  anuncia `screen.qr` em `initialize.capabilities`; sem isso, um jogo à
  venda mostra o endereço numa linha "Para comprar em".
- **Baixar e Instalar**, dois passos no detalhe:
  1. **Baixar** (com progresso) traz o arquivo para `HOME/downloads/`: só
     jogos grátis e "pague quanto quiser", só arquivos com a extensão de um
     sistema ligado. Um `.zip` (ROM junto com manual e capa) é aberto e só a
     ROM fica. Se a rede cai no meio (Wi-Fi desligado, o aparelho
     suspenso), o botão mostra **Esperando a rede…** e o download tenta de
     novo sozinho, de onde parou, por até 3 minutos (2 s, 4 s… até 15 s entre
     as tentativas). Depois disso, ou ao fechar o app, ele mostra
     **Continuar download** e retoma de onde parou (`Range`).
  2. **Instalar** manda `rom.install` na hora (o aperto é a ação do usuário
     que o launcher exige); o launcher copia a ROM, a capa e os dados para a
     biblioteca, e o arquivo baixado é apagado. Depois: **Jogar** e
     **Remover**. Um arquivo baixado e não instalado continua oferecendo
     **Instalar** ao reabrir o app, e **Apagar download** (X).
- **Atualizações**: o app guarda de que arquivo do itch.io veio cada jogo
  instalado (o `upload_id` e o `ETag` do CDN). Uma vez por dia, ao abrir, e
  ao abrir o detalhe de um jogo instalado, ele compara com a página do jogo:
  se aquele arquivo saiu e outro para o sistema entrou, ou se o CDN serve
  outro arquivo com o mesmo id, a lista mostra o selo **Atualização** e o
  detalhe, **Atualizar**. Baixar e **Instalar atualização** trocam o jogo
  no lugar (`rom.install` com `replace`): mesmo arquivo, mesmo nome, os saves
  continuam. Só com um launcher que anuncia `rom.install.replace`; ports
  não entram (o PortMaster cuida dos dele).
- **Comprados** (chip, quando o launcher anuncia `screen.qr`): sem conta, o
  item **Entrar com o celular** mostra um código QR com o login do itch.io
  (OAuth authorization code com PKCE, aplicativo OAuth do ArchR, client ID
  `1dd2c8d4056e4fdec26511e144482da3`, callback
  `https://arch-r.io/itchio/callback/`); B fecha e cancela. No celular, o
  itch.io manda para a página do arch-r.io com um código de uso único, que
  ela deixa em `https://arch-r.io/api/itchio-login/<state>` por alguns
  minutos (o `state` tem 52 letras aleatórias, 260 bits); o app busca ali a
  cada 3 s e troca o código pela chave com o verificador PKCE, que nunca sai
  do console: sozinho o código não vale nada. Conectado, a lista traz os jogos
  da conta (`/profile/owned-keys`) e eles baixam como os grátis, pela API
  (`/games/<id>/uploads`, `download-sessions`, e o endereço do arquivo lido
  do redirecionamento sem segui-lo). A chave fica em `HOME/account.json`
  (0600) e só vai para `https://api.itch.io/`. A linha **Chave da API**
  (secreta) nos ajustes também serve. **Sair** apaga a chave.
- **Falhas** aparecem num aviso e numa linha "Última tentativa" no detalhe,
  com o motivo (o do launcher, quando é ele que recusa), e vão para o log.
- **PortMaster**: jogos do itch.io que o catálogo público do PortMaster
  marca como prontos para rodar (`rtr`) em aarch64. A capa na lista é a
  imagem do próprio catálogo do PortMaster (o arquivo `attr.image` na pasta
  do port no repositório `PortMaster-New`), sem pedir a página de cada jogo
  ao itch.io; o detalhe lê a página do itch.io para as capturas e as
  marcações de conteúdo. O módulo não baixa nem grava nada de port:
  o botão é **Instalar** (um passo só) e pede `port.install` no mesmo
  instante do aperto (o launcher exige até 5 s); o launcher roda o
  instalador do próprio PortMaster e manda o progresso (`port.progress`).
  **Remover** pede `port.remove`; o launcher pergunta. Um port que o
  usuário já instalou pelo PortMaster aparece como
  "Já instalado pelo PortMaster", sem Remover. Sem a página do itch.io, o
  detalhe do port sai só com os dados do PortMaster.
- **Espaço**: ROMs e ports contam na cota de 2 GiB do módulo; a página de
  ajustes mostra o uso (de `rom.list`) e uma instalação recusada pela cota
  vira aviso.
- **Sem rede**: listas, páginas e capas guardadas continuam valendo; o
  cabeçalho mostra "Sem conexão".

## Ajustes (START no app, ou Configurações › Sistema › Módulos › Itch.io)

| linha | padrão | efeito |
|---|---|---|
| Conteúdo adulto | desligado | mostra jogos que o autor marcou como adultos; ao ligar, o app pergunta "Tenho 18 anos ou mais e quero ver conteúdo adulto" e só com "sim" passa a mostrá-los (um "não" desliga o ajuste de novo). A resposta fica guardada; desligar o ajuste, no app ou antes de abri-lo, esquece a resposta |
| Violência e terror | ligado | jogos com tags de violência intensa ou terror |
| Jogos pagos | ligado | lista também jogos à venda; o detalhe mostra o endereço da página para comprar no itch.io |
| Ordem | Populares | ordem inicial do catálogo |
| Sistemas mostrados | todos | quais chips aparecem |
| Apagar capas e listas guardadas | — | limpa `HOME/cache` |

Os filtros seguem as marcações dos autores no itch.io (o aviso 18+ da
página, as tags) e podem faltar: um jogo só some quando o autor o marcou.
Os feeds comuns do itch.io já deixam de fora os jogos adultos; com o ajuste
ligado (e a idade confirmada) entram os feeds `nsfw/`.

## Permissões (API 4)

| no `module.toml` | para quê |
|---|---|
| `[app]` (`home = "catalog"`) | o item **Itch.io** no carrossel e as telas do app |
| `net = true` | itch.io (listas, páginas, downloads, imagens), o catálogo do PortMaster e as imagens dele no GitHub |
| `install = ["gb", "gbc", "gba", "nes", "megadrive", "pico-8", "ports"]` | `rom.install`/`rom.remove` nesses seis sistemas e `port.install`/`port.remove`, só para jogos que o próprio módulo instalou; ROMs e ports contam na cota de 2 GiB do módulo |
| `launch = true` | **Jogar** um jogo instalado (`game.launch`) |

Nenhuma leitura da pasta de ROMs nem da biblioteca: o módulo só sabe o que
ele mesmo instalou (`rom.list`, `port.list`). Toda instalação e remoção
passa pelo launcher, logo depois de um aperto do usuário no app; remover
sempre passa pela pergunta do launcher.

## Como fala com o itch.io

Tudo verificado no site em 2026-11-09, com páginas salvas em
`tests/fixtures/` para os testes rodarem sem rede.

- Listas: `https://itch.io/games/[newest/][free/][nsfw/]<tags>.xml?page=N`
  (36 jogos por página). Filtros por sistema, escolhidos pela quantidade de
  ROMs que trazem: GB `tag-gameboy-rom`; GBC `tag-gameboy-color` e `tag-gbc`;
  GBA `tag-gameboy-advance/tag-homebrew` e `tag-gba-rom`; NES `tag-nes-rom` e
  `tag-homebrew/tag-nes`; Mega Drive `tag-homebrew/tag-sega-genesis` e
  `tag-homebrew/tag-mega-drive`; PICO-8 `made-with-pico-8`. Tags de
  plataforma sozinhas (`tag-nes`, `tag-gameboy`) trazem sobretudo jogos de PC
  em estilo retrô.
- Página do jogo: `itch:path` (id), título, autor, gênero, data, tags,
  capturas, descrição, preço (`buy_row`, `min_price`) e o aviso 18+
  (`content_warning_widget`).
- Download grátis: `POST <jogo>/download_url` (token CSRF da página,
  `suggested_amount=0`) → página de download (`data-upload_id`, nomes,
  tamanhos, outro token) → `POST <jogo>/file/<upload>` com o id numérico de
  dentro da chave → link do CDN, que vale 60 s, aceita `Range` e dá o nome
  real do arquivo em `Content-Disposition`.
- Respeito ao site: `User-Agent: ArchR-Itchio/<versão> (+https://arch-r.io)`,
  um pedido a cada 2 s ao itch.io, o cookie de sessão do próprio site
  guardado (sem ele o itch.io responde 429 rápido), espera e nova tentativa
  em 429; imagens (`img.itch.zone` e as do PortMaster no GitHub) com 250 ms
  entre pedidos; e cache:
  listas 6 h, páginas 24 h, catálogo do PortMaster 24 h, imagens 30 dias.
  Feeds `nsfw/` só com o conteúdo adulto ligado e a idade confirmada; abrir
  o app com o ajuste desligado esquece uma confirmação antiga.
- O cache das páginas lidas leva o número do formato (`cache/v3/`): quando
  um parser muda o que guarda, o número sobe e as páginas antigas são lidas
  de novo em vez de mostrar o resultado velho. Capas e capturas não mudam.

## Processo

- O trabalho de rede roda em 4 threads fixas com uma fila (as do usuário na
  frente, as capas atrás): o sandbox permite 32 tarefas no total, e uma
  thread por tarefa estourava esse limite com troca rápida de chips (o
  `spawn` falhava e o app abortava).
- Uma lista que deixou de ser mostrada (outro chip, outra ordem) para no
  próximo pedido; o resultado que chega atrasado é ignorado.
- Pânico: uma linha no log (`panic in <thread> at <arquivo:linha>: …`); uma
  tarefa que entra em pânico perde só o próprio trabalho (o app recebe a
  falha, nada fica "Baixando…" para sempre) e o app continua.

## Arquivos

`module.toml`, `bin/itchio` (no pacote; sai do build), `locales/` (en,
pt_BR, es, ru), `icons/` (Lucide 0.468.0, sem modificação), `src/`, `tests/`.
No aparelho, o módulo guarda em `HOME` (`module-data/itchio`): `cache/`,
`downloads/` (arquivos parciais e as ROMs baixadas ainda não instaladas) e
`state.json` (jogos instalados por ele, downloads prontos e parciais, a
resposta da idade).

Log: uma linha por passo no stderr (feeds, páginas, início, fim e falha de
cada download com a causa, pedidos de instalação e o código da resposta):
`journalctl -u 'archr-mod-itchio*'`.

## Build

```
cargo test
cargo build --release --target aarch64-unknown-linux-musl
```

Binário estático (musl), sem depender da glibc da imagem. O
`.cargo/config.toml` liga com o `rust-lld` e as bibliotecas musl que vêm com
o alvo do Rust (`rustup target add aarch64-unknown-linux-musl`), e compila a
parte em C/assembly do `ring` com `clang --target=aarch64-linux-musl`
(precisa de `clang` e `llvm-ar`). Perfil de release: `opt-level = "s"`,
LTO, um codegen unit, `panic = "unwind"` (para pegar pânicos por tarefa),
`strip`.

Crates, poucas e conhecidas:

- `ureq` (com `rustls`): HTTP bloqueante simples, TLS em Rust puro com as
  raízes do Mozilla embutidas; sem OpenSSL nem certificados do sistema.
- `serde` e `serde_json`: o protocolo é JSON e as respostas do itch.io e do
  PortMaster também.
- `quick-xml`: leitor pequeno e rápido para os feeds RSS.
- `miniz_oxide`: só o inflate, para tirar a ROM de um `.zip`.
- `base64`: a chave de download do itch.io traz o id em base64 (já vem com
  o `ureq`).

O HTML das páginas é lido com funções próprias em `src/html.rs` (achar tags
por nome e classe, ler atributos, virar texto); um parser de HTML completo
aumentaria o binário e as páginas do itch.io são regulares.

## Publicar uma versão

Suba `version` no `module.toml`, faça o commit e a tag `v<versão>`, e gere o
pacote fora da pasta do módulo:

```
tools/package.sh v<versão> ../dist
```

O script compila o binário, monta `itchio/` a partir do `git archive` da tag
(sem `src/` e `tests/`) com `bin/itchio`, e grava
`itchio-<versão>.tar.gz`. Release `v<versão>` com o `.tar.gz`, o
`module.toml` e o `preview.png`.

## Créditos

- O fluxo do site (feeds, página do jogo, download grátis) foi aprendido na
  documentação do [NextUI-Itchio-Pak](https://github.com/carroarmato0/NextUI-Itchio-Pak)
  (MIT), em `docs/itchio-interaction-flow.md` e `docs/features.md`, e
  conferido no site. Nenhum código dele está aqui.
- [PortMaster](https://github.com/PortsMaster/PortMaster-New) (MIT): o módulo
  só lê o catálogo público `ports.json` da última release; instalar é do
  launcher, com o instalador do PortMaster.
- Ícones [Lucide](https://lucide.dev) 0.468.0 (ISC).
- itch.io é marca do itch corp. Este app não é oficial nem endossado.

Licença: MIT (`LICENSE`).

---

**English summary.** Unofficial itch.io app for archr-launcher (modules API
4): a carousel item opening a catalog of free homebrew games for Game Boy,
GBC, GBA, NES, Mega Drive and PICO-8, plus itch.io games that run through
PortMaster. The module only describes screens (JSON lines over
stdin/stdout); the launcher draws them. It downloads free and
pay-what-you-want games with itch.io's own download flow, keeps only files
whose extension fits a system (taking the ROM out of a zip), and resumes
interrupted downloads. Installing is a second press ("Install"), which sends
`rom.install` to the launcher; removing goes through the launcher's own
question (`rom.remove`/`port.remove`). PortMaster ports are installed by the
launcher (`port.install`); the module only reads PortMaster's public catalog
and uses its pictures as list covers. Permissions: `[app]`, `net`,
`install` (the six systems and `ports`, 2 GiB quota) and `launch`. Adult content is off by default and
turns on only after an age confirmation; violence/horror and paid games are
on by default. Built as a static aarch64 musl binary with `ureq`/`rustls`,
`serde_json`, `quick-xml`, `miniz_oxide` and `base64`. The itch.io site flow
was learned from the NextUI-Itchio-Pak documentation (MIT) and verified
live; no code was copied.
