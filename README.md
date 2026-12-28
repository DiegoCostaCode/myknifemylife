# 🔪 My Knife, My Life (`my-knife-my-life`)

> *Because everyone deserves a liquid CS2 skin below market floor.*  
> Radar assíncrono e motor de análise de mercado em **Rust** para a API oficial do **CSFloat** — com verificação em 2 estágios (*floor* concorrente + histórico real de vendas), caçador de **Buy Orders (encomendas)**, validador rápido de ofertas **P2P**, saída **token-otimizada para LLMs** (`--format llm`, ~70% menos tokens que JSON), alerta sonoro sutil sintetizado em memória e integração oficial com **Meta WhatsApp Cloud API**.

---

## ✨ Por que este projeto existe?

Caçar oportunidades de revenda no CSFloat manualmente (ou confiando apenas em `best_deal` / `predicted_price`) sofre com três problemas clássicos:
1. **Falsos positivos de liquidez:** skins *float-capped* (`Doppler/Fade/Marble Fade MW`, `Crimson Web/Ultraviolet FN`), `StatTrak™` e `Well-Worn/Battle-Scarred` parecem baratas no papel, mas travam capital por semanas.
2. **Preços de referência inflados:** o `predicted_price` muitas vezes fica acima do menor anúncio concorrente (*floor*) ou da mediana real das vendas concluídas.
3. **Custo de tokens para análise por IA:** despejar dezenas de anúncios em JSON formatado para um agente LLM analisar consome ~4x mais tokens do que um dossiê tabular compacto.

**`my-knife-my-life`** resolve isso separando **coleta + matemática determinística em Rust** da **análise qualitativa por LLM** (ou acompanhamento humano com alertas).

---

## 🏗️ Arquitetura (Ports & Adapters)

```text
src/
├── main.rs                    # CLI (clap): scan, watch, buy-orders, check, test-sound, test-whatsapp
├── config.rs                  # Config tipada (env + flags), aliases de facas (--knives) e validação
├── domain/
│   ├── knife.rs               # Modelos CSFloat, classificação Knife/Glove/WeaponSkin, armadilhas float-capped,
│   │                          # SalesSummary (7d/30d, med10, trend3v10, P10, min30d) e normalização P2P
│   └── analyzer.rs            # Regras puras: benchmark triplo, lucro líquido (-2% taxa), diagnóstico de NearMiss
│                              # e motor de BuyOrderOpportunity (gap no livro + fills históricos reais)
├── ports/
│   ├── notifier.rs            # async trait Notifier (Console, Sound, WhatsApp)
│   └── store.rs               # trait SeenStore (deduplicação)
└── adapters/
    ├── csfloat.rs             # Cliente oficial CSFloat (listings, floor, /history/{item}/sales, /listings/{id}/buy-orders)
    │                          # Header Authorization sem "Bearer", rate-limit dinâmico + backoff automático
    ├── fx.rs                  # Cotação USD/BRL ao vivo via AwesomeAPI (com fallback seguro)
    ├── report.rs              # Formatadores --format llm (TSV compacto), json e console
    ├── store_json.rs          # Persistência local em data/seen_listings.json com TTL de 14 dias
    └── notifier/
        ├── console.rs         # Cards legíveis no terminal
        ├── sound.rs           # "Plim" sutil de sino/cristal (C6 -> G6) sintetizado em PCM na RAM (Win32 PlaySoundW)
        └── whatsapp.rs        # Meta WhatsApp Cloud API oficial (modos `text` 24h e `template` Utility)
```

### Principais diferenciais técnicos
* **100% APIs Oficiais (zero scraping / zero Playwright):** consome apenas a Developer API oficial do CSFloat respeitando dinamicamente `X-RateLimit-Remaining` e `X-RateLimit-Reset`, com deduplicação por `market_hash_name` no Pass 1 para maximizar a cobertura por cota.
* **Benchmark Triplo Conservador:** só aprova uma oportunidade se o preço bater `min(reference, active_floor, median_10_sales)` já descontando a taxa de venda de **2%** do CSFloat e exigindo giro real mínimo (`--min-sales-7d`).
* **Filtro de armadilhas *float-capped*:** bloqueia automaticamente `Doppler / Gamma Doppler / Marble Fade / Fade / Tiger Tooth` em **MW** (cap `0.08`) e `Crimson Web / Ultraviolet / Night / Safari Mesh / Boreal Forest / Forest DDPAT / Urban Masked / Scorched` em **FN** (cap `0.06`).
* **Saída `--format llm` (~70% menos tokens que JSON):** TSV separado por `TAB` com cabeçalho único e `base_url` declarada uma única vez em `# META`, além de `trend3v10` (tendência das últimas 3 vendas vs. 10), flag `low_flt` (floats nos melhores ~15% da faixa), confiabilidade do vendedor (`seller_ok%`) e seção `# NEAR_MISSES` (captura joias como luvas FT `0.15x` listadas no preço de floor). Logs são redirecionados para `stderr` para manter `stdout` 100% limpo.
* **Alerta sonoro "plim" sem dependências externas:** sintetiza uma onda WAV PCM 16-bit/44.1kHz de 460ms (quinta justa `C6 → G6` com ataque suave de 8ms e decaimento exponencial) tocada diretamente da RAM no Windows via `winmm::PlaySoundW` (*no-op* seguro em Linux/Docker).
* **Pronto para containers ARM64:** `Dockerfile` multi-stage usando `rustls-tls` (sem dependência de OpenSSL).

---

## ⚙️ Instalação & Configuração

### Pré-requisitos
* **Rust** (Edition 2024 / Cargo)
* **CSFloat Developer API Key:** gere em [`https://csfloat.com/profile`](https://csfloat.com/profile) → aba **Developers** → **New Key**.

### Setup rápido
```powershell
git clone https://github.com/DiegoCostaCode/myknifemylife.git
cd myknifemylife
Copy-Item .env.example .env
```

Edite o `.env` (ignorado no `.gitignore`) e preencha sua `CSFLOAT_API_KEY`:
```env
CSFLOAT_API_KEY=sua_chave_aqui
```
*(A chave do CSFloat é enviada pura no header `Authorization`, **sem** prefixo `Bearer`.)*

---

## 🚀 Comandos Disponíveis

### 1. Caçador de Oportunidades de Buy Order (`buy-orders`)
Cruza o *floor* ativo, as últimas 40 vendas concluídas (`/history/{item}/sales`) e o livro de encomendas ativas (`/listings/{id}/buy-orders`) para encontrar skins líquidas onde o desconto desejado **já aconteceu de verdade no histórico** e ainda há espaço para assumir o **#1 da fila** com margem líquida:

```powershell
# Facas e luvas (R$ 400 – R$ 1.000, alvo de 6% abaixo do mercado, giro >= 5 vendas/7d)
cargo run --release -- --item-scope knives-and-gloves --min-budget-brl 400 --max-budget-brl 1000 --min-sales-7d 5 --min-net-margin-pct 3 --scan-pages 4 buy-orders --target-discount-pct 6 --max-skins 15

# Dossiê compacto em TSV para análise qualitativa por LLM (~70% menos tokens que JSON)
cargo run --release -- --format llm --item-scope knives-and-gloves --min-budget-brl 1000 --max-budget-brl 3000 --min-sales-7d 5 buy-orders --target-discount-pct 6 --max-skins 15
```

### 2. Varredura Sob Demanda (`scan`)
```powershell
# Todas as skins líquidas (facas, luvas e armas — ignora caixas/adesivos/agentes)
cargo run --release -- --dry-run --min-budget-brl 1000 --max-budget-brl 3000 --min-discount-pct 4 --min-net-margin-pct 1.5 scan

# Saída ultra-compacta para LLM (TSV) ou JSON minificado
cargo run --release -- --dry-run --format llm --min-budget-brl 1000 --max-budget-brl 3000 scan
cargo run --release -- --dry-run --format json --min-budget-brl 1000 --max-budget-brl 3000 scan

# Focado em modelos específicos de faca via def_index direto no CSFloat
cargo run --release -- --dry-run --knives m9,karambit,butterfly,bayonet,talon,skeleton,stiletto --min-budget-brl 1500 --max-budget-brl 3200 scan
```

### 3. Monitoramento Contínuo com "Plim" Sutil (`watch`)
```powershell
# Calibrado para respeitar a cota de ~200 req/h do endpoint /listings (~60-90 req/h)
cargo run --release -- --item-scope knives-and-gloves --min-budget-brl 400 --max-budget-brl 1500 --min-discount-pct 4.5 --min-net-margin-pct 2.0 --min-sales-7d 5 --scan-pages 1 watch --interval-secs 120
```

Testar o alerta sonoro sutil ("plim") e ajustar o volume (`0.05` a `1.0`):
```powershell
cargo run --release -- --sound-volume 0.22 test-sound
```

### 4. Validador Instantâneo de Ofertas P2P (`check`)
Compara qualquer oferta em BRL (somando taxa opcional de intermediador) com a mediana real de vendas e o floor ativo do CSFloat, devolvendo o veredito e a **contraproposta máxima** para lucrar líquido. Atalhos como `(FN)`, `(MW)`, `(FT)`, `(WW)`, `(BS)` e o símbolo `★` são expandidos automaticamente:

```powershell
cargo run --release -- check "Bayonet | Black Laminate (WW)" --price-brl 700 --extra-fee-pct 5 --target-roi-pct 6
```

### 5. Meta WhatsApp Cloud API (Opcional)
Para receber alertas oficiais no WhatsApp:
1. Crie um app Business em [developers.facebook.com](https://developers.facebook.com/) → adicione o produto **WhatsApp** → copie `Phone Number ID`, `Access Token` e seu número (`5511999998888`) para o `.env`.
2. Escolha `WHATSAPP_MODE=text` (janela gratuita de 24h) ou `WHATSAPP_MODE=template` (alertas proativos 24/7 via template *Utility* `knife_deal_alert` com 5 variáveis `{{1}}..{{5}}`).
3. Valide a entrega:
   ```powershell
   cargo run --release -- test-whatsapp
   ```

---

## 📊 Exemplo de Saída `--format llm` (TSV Token-Otimizado)

```text
# META mode=buy_orders ts=2026-12-27T21:27:56Z usd_brl=5.6487 scope=KnivesAndGloves budget=1000-3000 target_disc=6.0% min_s7d=5 checked=15 opps=2 misses=10 base_url=https://csfloat.com/item/
# BUY_ORDER_OPPS
kind	skin	bid_brl	bid_usd	top_bo	bo_qty	fair	floor	med10	disc%	net_brl	roi%	fills30d	fills7d	min30d	p10	s7d	trend3v10	id
glove	★ Sport Gloves | Omega (Minimal Wear)	1892	335.01	335.00	1	373.45	373.45	380.15	10.3	175	9.2	10	7	320.00	337.99	36	+0.4%	1057309417025962304
knife	★ Flip Knife | Fade (Factory New)	1384	245.01	245.00	1	263.55	263.55	267.16	7.0	75	5.4	17	11	222.00	235.45	30	-1.1%	1057169660627258878
```

---

## 🧪 Testes & Docker (ARM64 Ready)

```powershell
# Testes unitários (domínio, filtros float-capped, Buy Orders, TSV, WAV PCM e normalização P2P)
cargo test
```

```bash
# Build & execução em container (compatível com OCI ARM64 / Linux)
docker build -t my-knife-my-life:latest .
docker run --rm --env-file .env -v $(pwd)/data:/app/data my-knife-my-life:latest watch
```

---

## ⚠️ Aviso

Este projeto é uma ferramenta de análise pessoal e portfólio construída exclusivamente sobre APIs públicas/oficiais (respeitando rate limits). Não executa compras automáticas e não constitui recomendação financeira — skins de jogos são ativos de alto risco sujeitos à volatilidade de mercado, câmbio e *trade hold* de 7 dias da Steam.
