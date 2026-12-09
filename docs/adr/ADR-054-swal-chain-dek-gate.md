# ADR-054 — Sovereign DEK gate: on-chain receipt before releasing a wrapped key

| Campo | Valor |
|-------|--------|
| **ID** | ADR-054 |
| **Estado** | Propuesto |
| **Fecha** | 2026-12-07 |
| **Autores** | Xavier architecture contributors |
| **Relacionados** | ADR-009 (red soberana), ADR-046 (settlement/currency), auditoría de estabilidad 2026-12-06 (§3 y §8.1) |

## Contexto

`market-v2` entrega una DEK envuelta por tres rutas HTTP: creación de grant,
lectura de un grant y listado de grants. Antes de esta decisión ninguna de ellas
consultaba la cadena: el comprador, el dataset y el `content_hash` eran
afirmaciones del cliente sin autenticar o, directamente, no existían.

`swal-chain` autoriza un `AccountId`, que es la clave pública **ed25519** del
comprador (`cores/swal-chain/src/rpc.rs`, `marketplace.rs`). La clave envuelta,
en cambio, se cifra a una clave **X25519**. Son representaciones distintas y no
hay endpoint que las relacione.

La auditoría de estabilidad (2026-12-06) marcó como P0 que el verificador
enviaba la X25519 como `buyer`, que el dataset on-chain no estaba ligado al
listing ni firmado, y que ningún cliente enviaba ese campo.

## Opciones que compiten

| Opción | Descripción | Coste/complejidad esperada |
|--------|-------------|----------------------------|
| A. Persistir un mapeo `AccountId → X25519` | El comprador registra su clave X25519 con una firma ed25519; el grant guarda el `AccountId` verificado. | Medio: nueva tabla, nueva ruta firmada, migración y un paso de registro obligatorio para todo comprador. |
| B. Vínculo criptográfico por conversión de Montgomery | El `AccountId` autenticado firma la petición; su forma Montgomery **es** la clave X25519 a la que se envuelve. La puerta compara ambas. | Bajo: sin tabla, sin migración, sin endpoint nuevo. Exige que el comprador derive su clave X25519 de su clave ed25519. |
| C. Mantener el estado previo | El cliente declara `buyer` y `dataset`. | Nulo, pero la puerta es decorativa: no prueba pago ni identidad. |

## Decisión

Se adopta **B**, con los siguientes términos:

1. La puerta se activa con `XAVIER_SWAL_CHAIN_RPC` (URL base del API HTTP de
   `swal-node`). Sin la variable, el comportamiento es el anterior.
2. Las tres rutas que devuelven clave envuelta verifican
   `GET /v1/marketplace/access/{dataset_id}/{buyer}` antes de liberarla:
   `POST /v2/marketplace/grants`, `GET /v2/marketplace/grants/{id}` y
   `GET /v2/marketplace/grants?buyer_id=`.
3. `buyer` es siempre el `AccountId` ed25519 con el que se consulta la cadena.
   La clave envuelta debe ser su forma Montgomery
   (`ed25519_dalek::VerifyingKey::to_montgomery`), y eso es lo que liga el
   `AccountId` a la X25519 a la que se envuelve.
   - En las lecturas de grant (`GET /v2/marketplace/grants/{id}` y el listado),
     el `AccountId` sale del **actor firmado** (`Actor::verify`), nunca de un
     parámetro: `?buyer_id=` solo se acepta si es la forma Montgomery del actor
     y las claves se envuelven a ese mismo `AccountId`.
   - En la creación, el body firmado por el vendedor lleva `buyer_chain_id_hex`;
     la firma canónica del grant (también del vendedor) liga la X25519 y la clave
     envuelta. El vínculo `AccountId → X25519 → grant` es **transitivo**: no hay
     ningún campo de identidad sin firmar, y el comprador no necesita firmar un
     mensaje adicional.
4. `dataset_id` y `content_hash` provienen del **listing persistido**, no del
   body de la petición. Se añaden `on_chain_dataset_id` y
   `on_chain_content_hash` al listing; ambos viajan en el body firmado de
   creación del listing y son inmutables después. Un listing sin binding no
   libera clave: creación y lectura individual responden `409`; el listado por
   comprador responde `200` con el grant saneado, sin material de clave.
5. El listado por `listing_id` no devuelve material de clave con la puerta
   activa: el vendedor no puede probar la cuenta de cada comprador.
6. La consulta al nodo corre en `spawn_blocking` con deadline; nodo caído,
   timeout, respuesta inválida o configuración inválida → `503`; recibo ausente
   o discordante → `403`. Nunca se libera clave sin recibo positivo.
7. Origen seguro: solo `http://` en loopback. Un `https://` **se rechaza
   siempre**: `Mode::Ready` está atado a `SwalChainVerifier<StdHttpTransport>`,
   que no trae cliente TLS, y no existe punto de inyección. `http://` remoto
   exige `XAVIER_SWAL_CHAIN_ALLOW_PLAINTEXT_REMOTE=1` y viaja en claro.
   `localhost` se valida por nombre al configurar y por dirección resuelta al
   conectar, para que un `/etc/hosts` manipulado no desvíe la consulta.
   Una variable presente pero vacía o no UTF-8 deja la puerta en `Invalid`
   (503), no en `Disabled`: para apagarla hay que **quitar** la variable.
8. La lectura del grant se relee del store **después** de esperar al nodo: una
   revocación o una expiración que ocurra durante esa espera devuelve el grant
   saneado (sin `wrapped_key_hex`, `ephemeral_pubkey_hex` ni `nonce_hex`). Un
   recibo positivo no revive un grant muerto.

## Consecuencias

- Un comprador que envuelva a una clave X25519 aleatoria no puede probar su
  titularidad; con la puerta activa sus grants no se liberan. Es el fallo
  cerrado esperado, no un bypass.
- Los grants creados antes de esta decisión con claves no derivadas siguen
  existiendo pero no liberan clave bajo la puerta.
- El vendedor sigue controlando qué `content_hash` declara al crear el listing;
  la puerta garantiza que el recibo corresponde a *ese par* `(dataset_id,
  content_hash)` y a *ese* comprador, no que el contenido servido coincida con
  el hash. El binding es por par, no por listing: cualquier listing, de
  cualquier vendedor, que declare el mismo par queda cubierto por el mismo
  recibo. Esa segunda comprobación vive en el cliente:
  [`market_v2::client`](../../src/market_v2/client.rs).
  **M2, cerrado el 2026-12-08:** el cliente ya no se ancla al listing.
  `verify_and_open_pack_against_receipt` recalcula el hash sobre los bytes
  descargados y lo compara con el `content_hash` del recibo que el comprador lee
  de `swal-node` con `fetch_access_receipt`; un Xavier comprometido que sirva
  listing y pack coherentes entre sí pero distintos de la cadena es rechazado.
  `verify_and_open_pack` (hash procedente del listing) sigue pública por
  compatibilidad y queda documentada como **no** anclada a la cadena.
  **Límite conocido restante:** la credencial firmada del listing
  (`ListingCredential::content_hash`) no cubre `on_chain_dataset_id`,
  `on_chain_content_hash` ni el `meta` que entra en el hash. Un consumidor que
  confíe en la credencial para esos campos —en vez de en el recibo— sigue sin
  poder detectar a un nodo de mercado comprometido. Cerrarlo exige que el
  binding entre en la credencial firmada; no se hizo en este cambio.
- El log de auditoría no es una cuarta vía de liberación: se escribe con el
  grant **saneado** y, además, se redacta al leerlo, porque una fila escrita
  antes de esta regla seguiría conteniendo la clave. El hash de la cadena se
  calcula sobre el JSON almacenado, así que la redacción de lectura no rompe
  `verify` del servidor.

## Modelo de amenaza

**Qué protege la puerta:**
- A un vendedor automatizado frente a compradores que no pagaron: sin recibo
  positivo no hay clave.
- A los grants ya existentes frente a un comprador que presenta un `buyer` o un
  `content_hash` inventados.
- Frente a un cliente que declara el dataset de otro: el par (dataset, hash)
  sale del listing persistido. Un vendedor sí puede declarar cualquier par en su
  propio listing, así que la puerta no prueba quién registró el dataset en
  cadena; solo prueba que el comprador pagó ese par.

**Qué NO protege:**
- Fugas del propio vendedor: él controla el listing y puede entregar la clave
  por otra vía.
- Un nodo de mercado comprometido que sirva listing y pack coherentes entre sí:
  un cliente que verifique contra el recibo de `swal-node` lo detecta (M2); uno
  que siga usando el hash del listing, no. La credencial firmada del listing
  todavía no cubre los campos del binding.
- Una cadena o un `swal-node` locales comprometidos: en loopback no hay TLS y
  las respuestas no van firmadas. La única defensa es que el proceso local no
  esté comprometido.

## Costes asumidos de la opción B

La X25519 se deriva del escalar de firma ed25519 (mismo patrón que
`libsodium sk_to_curve25519`). Consecuencias que la decisión acepta:

- No funciona con wallets hardware ni con KMS que no exporten el escalar.
- No permite rotar la clave de cifrado sin rotar la cuenta.
- Comprometer la cuenta compromete todos los grants históricos.
- El escalar derivado no se borra de memoria con `zeroize`.
- Una revocación concurrente con la consulta al nodo retiene la clave: la
  lectura se relee del store después del `await`, porque el snapshot previo no
  lleva `revoked_at_ms`. Una expiración concurrente se sanea con el reloj fresco:
  el snapshot ya lleva `expires_at_ms`, así que la relectura solo es
  imprescindible para la revocación. El coste es una lectura SQLite extra por
  grant liberado.
- `crates/xavier-market/src/settlement.rs` (planificación de settlement Amoy y
  escrow) se retira: no tenía consumidores en el workspace y ADR-046 mantiene el
  settlement on-chain fuera de v1. La configuración `market.settlement=on_chain`
  y `market.anchor_mode=live_amoy` sigue rechazándose al arrancar.
- `src/polygon_anchor` se conserva: lo usan `cli/commands/node.rs`,
  `node_identity/hybrid_pack.rs`, el anclaje dry-run de `market-v2` y los E2E de
  login descentralizado y rollup Merkle.

## Integración del cliente y piloto local (2026-12-07)

No existía cliente de grants. `panel-ui/src/maloca/api.ts` solo lee listings,
receipts y consentimiento desde el navegador, y `@swal/chain-client` habla con la
cadena, no con Xavier. Ninguno firma con una cuenta ed25519 ni puede custodiar
una DEK envuelta. El cliente real del piloto pasa a ser
`src/market_v2/client.rs`:

- `MarketClient` firma cada mutación y cada lectura de clave con la cuenta
  ed25519 del llamador (`X-Xavier-Actor-*`), y soporta `http://` solo en loopback
  y `https://` en cualquier host (rustls).
- `publish_pack_listing` calcula `on_chain_content_hash` con
  `polygon_anchor::sealed_pack_content_hash` sobre los bytes que vende, y deriva
  `on_chain_dataset_id` del contenido cuando el vendedor no tiene a mano el id
  registrado en cadena (`pilot_dataset_id`). El id derivado es solo del piloto:
  el servidor nunca lo cree por sí solo, pregunta al nodo por el recibo.
- `BuyerIdentity::from_seed` deriva la clave X25519 del comprador como la forma
  Montgomery de su cuenta ed25519 y falla cerrado si no coinciden, así que el
  comprador no puede construir un par que la puerta vaya a rechazar.
- `verify_and_open_pack` recalcula el hash sobre los bytes recibidos y lo compara
  con el hash esperado antes de parsear el pack. Ese hash **no** debe salir del
  listing que devuelve Xavier: con la puerta encendida, el cliente obtiene el
  recibo del nodo con `fetch_access_receipt` y llama a
  `verify_and_open_pack_against_receipt`, que usa el `content_hash` del recibo.
  La función antigua se conserva para llamadores que ya tienen un hash de
  confianza; su documentación advierte que no está anclada a la cadena.

### M2 — cómo obtiene el cliente el recibo

El comprador consulta `swal-node` directamente, nunca a través de Xavier:
`fetch_access_receipt(node_base_url, dataset_id_hex, buyer_account_hex)` ejecuta
`GET /v1/marketplace/access/{dataset_id}/{buyer}` con el verificador bloqueante
en `spawn_blocking` y valida `has_access`, el eco de `dataset_id`/`buyer`, el
estado HTTP y que `content_hash` sea hex de 64 caracteres. El `dataset_id` que
usa como clave de consulta puede venir del listing (es solo una clave de
búsqueda): si el listing miente, el recibo devuelto no corresponderá al pack que
el nodo de mercado sirva y la verificación falla. El comprador configura la URL
del nodo por su cuenta y `fetch_access_receipt` solo acepta `http://` en
loopback: un nodo remoto exige un túnel autenticado que mantenga el último salto
en loopback, porque el transporte `std` del verificador no trae TLS.

Transporte remoto del piloto: `http://` en loopback, o un túnel autenticado
(`ssh -L 8545:127.0.0.1:8545 …`) que mantenga el salto en loopback. No se
habilita `http://` remoto: si hiciera falta, el operador tendría que activar
`XAVIER_SWAL_CHAIN_ALLOW_PLAINTEXT_REMOTE=1` en una red privada de confianza, y
el cliente seguiría rechazándolo.

Pruebas: `src/market_v2/tests/client_pilot_tests.rs` publica un pack fixture,
registra el recibo, crea y lee el grant con firmas reales, descarga el pack por
loopback, pide el recibo al nodo, verifica contra ese recibo, lo abre y descifra
con la DEK liberada; cubre además el comprador ajeno (403), el flujo con la
puerta apagada y el caso M2: listing y pack coherentes entre sí pero con un hash
distinto al del recibo son rechazados. La prueba de la puerta
(`src/market_v2/tests/swal_chain_gate_tests.rs`) cubre 409 por listing sin
binding en creación y lectura, 400 sin `buyer_chain_id_hex`, 403 por X25519 que
no es la forma Montgomery del `AccountId`, timeout del nodo y 503 en creación,
lectura y listado. El nodo `swal-node` es un stub de loopback: no hay fondos ni
transacciones reales, y el piloto contra un `swal-node` real aislado sigue
pendiente.

## Simulación

No ejecutada en este cambio. Por el precedente de ADR-046, el estado permanece
`Propuesto`: la simulación multi-escenario (`swal-adr-simulation`) y la
aceptación por el panel/owner quedan pendientes. Esta ADR documenta la decisión
técnica ya implementada, no la declara aceptada.

## Supuestos y su anclaje

| Parámetro | Valor usado | Fuente |
|-----------|-------------|--------|
| `buyer` on-chain es ed25519 | `AccountId::from_hex` sobre la clave del comprador | `cores/swal-chain/src/rpc.rs` (endpoint `marketplace/access`), `src/marketplace.rs` |
| Formato de la respuesta | `{has_access, receipt{dataset_id, buyer, purchased_at_height, price_paid_swal, content_hash}}` | `apps/xavier/crates/xavier-market/src/swal_chain_verifier.rs` |
| Timeout por defecto | 5 s por operación, deadline total 3× + 0.5 s | `DEFAULT_SWAL_NODE_TIMEOUT`, `swal_chain_gate.rs` |
