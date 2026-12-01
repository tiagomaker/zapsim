<div align="center">

# zapsim

**Simulador local da WhatsApp Cloud API para desenvolvedores.**
Aponte seu bot para `localhost`, converse com ele numa interface que imita um celular e inspecione cada webhook assinado — sem app na Meta, sem número de teste, sem túnel.

[![CI](https://github.com/tiagomaker/zapsim/actions/workflows/ci.yml/badge.svg)](https://github.com/tiagomaker/zapsim/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/tiagomaker/zapsim?sort=semver)](https://github.com/tiagomaker/zapsim/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

[English](README.md)

<img src="docs/demo.gif" alt="Demonstração do zapsim" width="900">

</div>

> [!NOTE]
> O zapsim é um projeto independente e **não tem afiliação, endosso ou patrocínio da Meta ou do WhatsApp**. "WhatsApp" é marca registrada de seu titular e aparece aqui só para descrever a compatibilidade da API.

## Por quê

Desenvolver em cima da Cloud API normalmente exige um app de desenvolvedor na Meta, um número de teste limitado a cinco destinatários, ngrok para receber webhooks e celulares de verdade para clicar nos botões. Casos de borda — rate limit, janela de 24 horas, template ainda pendente — são difíceis de reproduzir quando você precisa.

O zapsim é um binário único de ~6 MB que fala o mesmo contrato HTTP de `graph.facebook.com`:

- seu código envia mensagens com **as mesmas requisições** que vai usar em produção — só muda a URL base;
- o zapsim entrega **webhooks assinados com `X-Hub-Signature-256`**, com status `sent → delivered → read` realistas;
- a **interface web** faz o papel do cliente: responde, toca em botões, escolhe itens de lista, reage, manda mídia e localização;
- uma **API de controle** permite que sua suíte de testes faça tudo isso sem interface e injete falhas.

## Recursos

- 📨 **API de mensagens**: texto, imagem, vídeo, áudio, documento, figurinha, localização, contatos, interativas (`button`, `list`, `cta_url`), templates e reações, além de marcar como lida com indicador de digitação.
- ✅ **Validação rigorosa** com respostas de erro no formato da Graph API (`code`, `error_subcode`, `fbtrace_id`, `error_data.details`).
- 🔏 **Webhooks assinados** (HMAC-SHA256 do corpo bruto com o app secret), novas tentativas com backoff exponencial, log de entregas e reenvio com um clique.
- 🕐 **Regras de negócio**: janela de atendimento de 24 h (`131047`), só template fora da janela, rate limit por número (`130429`), objetos `pricing`/`conversation` nos status.
- 🧩 **Templates**: crie pela API (passam de `PENDING` para `APPROVED` e disparam `message_template_status_update`) ou carregue os seus a partir de um JSON exportado.
- 💥 **Modo caos**: latência nos webhooks, duplicação, perda, falhas `131026` aleatórias ou "as próximas N chamadas falham com o código X".
- 🇧🇷 **Particularidades do Brasil**: `wa_id` legado sem o nono dígito (opcional), para testar o clássico bug de comparação de números.
- 🦀 Feito em Rust (axum + tokio). Binário estático, imagem Docker, zero dependências em tempo de execução.

## Início rápido

```bash
zapsim --webhook-url http://localhost:3000/webhook
# abra http://127.0.0.1:4004
```

No seu bot, troque a URL base da Graph API por `http://127.0.0.1:4004/v23.0` e envie mensagens normalmente:

```bash
curl -s http://127.0.0.1:4004/v23.0/100000000000001/messages \
  -H "Authorization: Bearer qualquer-coisa" \
  -H "Content-Type: application/json" \
  -d '{"messaging_product":"whatsapp","to":"5511988881234","type":"text","text":{"body":"Olá 👋"}}'
```

Assim como em produção, mensagem livre para quem não falou com você nas últimas 24 horas retorna o erro `131047`. Faça o cliente escrever primeiro (pela interface ou com `POST /_zapsim/api/inbound`) ou envie um template.

Quer testar já? O [`examples/echo-bot`](examples/echo-bot/server.mjs) é um bot em Node 18+ sem dependências que valida a assinatura e responde com menus, listas e reações:

```bash
zapsim --webhook-url http://127.0.0.1:3000/webhook &
node examples/echo-bot/server.mjs
```

## Instalação

- **Binários prontos** para Linux (x86_64/arm64), macOS (Intel/Apple Silicon) e Windows em cada [release](https://github.com/tiagomaker/zapsim/releases).
- **Docker**: `docker run --rm -p 4004:4004 ghcr.io/tiagomaker/zapsim --webhook-url http://host.docker.internal:3000/webhook`
- **Código-fonte** (Rust 1.88+): `cargo install --git https://github.com/tiagomaker/zapsim --locked`

## Configuração, API e caos

Todas as opções de linha de comando têm variável de ambiente equivalente (`ZAPSIM_*`). A tabela completa de opções, os endpoints suportados, os códigos de erro, a API de controle e os exemplos de teste de caos e de CI estão no [README em inglês](README.md#configuration).

Exemplo rápido de caos — as próximas 3 chamadas falham com rate limit:

```bash
curl -X PUT http://127.0.0.1:4004/_zapsim/api/settings -H 'content-type: application/json' \
  -d '{"chaos": {"next_error": {"code": 130429, "count": 3}}}'
```

## Limitações

O zapsim simula a parte da Cloud API que bots usam no dia a dia. Não implementa flows, catálogo/commerce, chamadas, grupos, perfil comercial nem analytics, e guarda tudo em memória (reiniciou, zerou). Faça sempre uma validação final contra a API real antes de ir para produção.

## Licença

[MIT](LICENSE) © Tiago Centa
