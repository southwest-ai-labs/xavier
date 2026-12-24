# ADR-055 — Compra y venta de paquetes firmada por el nodo

| Campo | Valor |
|-------|--------|
| **ID** | ADR-055 |
| **Estado** | Propuesto (solo red de prueba) |
| **Fecha** | 2026-12-24 |
| **Autores** | Xavier architecture contributors |
| **Relacionados** | ADR-046 (moneda y liquidación), ADR-054 (entrega de la clave tras el recibo) |

## Contexto

El panel mostraba un botón de compra que solo anotaba un recibo, sin cobrar ni
entregar nada, y un formulario de venta deshabilitado porque el navegador no
puede firmar. El cliente de referencia de `market-v2` ya probaba el recorrido
completo, pero solo dentro de las pruebas.

## Decisión

1. **Firma el nodo, no el navegador.** `src/market_v2/trade.rs` guarda dos
   cuentas de prueba, vendedor y comprador, en `market-trade.sqlite3`, un archivo
   privado junto a la base del mercado.
2. **El paquete se cifra antes de ofrecerse.** El nodo valida el `.swalpack`,
   rechaza los registros en los que su detector encuentra datos personales o
   claves, vuelve a escribir los demás a partir de los valores revisados y los
   cifra. Son públicos el título, la licencia, el precio y el identificador y hash
   del paquete cifrado. El detector no es infalible: por eso el vendedor ve el
   contenido y confirma.
3. **El comprador confirma un precio.** El nodo compara ese precio y el hash con
   los de la cadena, y comprueba que puede entregar el paquete, antes de pagar. Si
   algo no coincide, no cobra.
4. **Pago y entrega se pueden reintentar.** Antes de pagar se consulta el recibo
   en la cadena; una entrega fallida se termina sin cobrar otra vez. Una compra sin
   terminar bloquea el retiro del paquete. Repetir una publicación interrumpida la
   continúa en vez de publicarla dos veces.
5. **Todas las rutas** de `/v2/marketplace/trade` exigen permiso de editar la
   configuración: gastan tokens y abren contenido comprado.
6. **Reparto por venta: 90 % vendedor, 8 % quema, 2 % fondo de incentivos.** Lo
   aplica `swal-chain` (`MARKETPLACE_*_BPS`); Xavier no lo calcula.

## Límites

- Solo acepta un nodo de cadena en esta misma máquina (`XAVIER_SWAL_CHAIN_RPC`
  en loopback) y firma para la red de prueba. Los tokens no tienen valor.
- Vendedor y comprador viven en el mismo nodo. Vender a otra máquina necesita una
  superficie pública que no existe.
- **No hay devoluciones.** La cadena paga al vendedor en el momento de la compra.
  Retener el pago y devolverlo exige cambiar el estado de `swal-chain`.
- Las claves de los paquetes y de las cuentas de prueba están en ese archivo sin
  cifrado propio. Protegerlas mejor es requisito antes de usar valor real.
- Dinero real: sigue bloqueado por la opinión legal que pide ADR-046.

## Configuración

`XAVIER_MARKET_V2=beta`, `XAVIER_SWAL_CHAIN_RPC` y, opcional,
`XAVIER_MARKET_V2_FAUCET_SEED` (cuenta que regala tokens de prueba; sin ella el
panel no ofrece recargar).
