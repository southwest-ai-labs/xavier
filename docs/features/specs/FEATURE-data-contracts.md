# FEATURE: contratos de datos, fotos y videos

**Estado:** `planned` (fases 0 a 2) y `deferred` (fases 3 a 5). La fase 1 tiene código y pruebas en la rama `feat/media-share`, apagado por defecto. Lo posterior no está implementado.
**Decisión:** [ADR-056](../../adr/ADR-056-revocable-data-contracts.md), [ADR-055](../../adr/ADR-055-node-signed-pack-trading.md)
**Registro:** `.gitcore/features.json`. Allí están los pasos, los criterios de aceptación, las pruebas, los huecos y las decisiones pendientes de cada ficha. Este documento solo fija lo que comparten.

## Fichas y orden

| Fase | Ficha | Resultado |
|---|---|---|
| 0 | `feat-pack-trade` | Compra y venta de memorias en la red de prueba. Código escrito |
| 1 | `feat-media-seal` → `feat-media-permit` → `feat-media-viewer` | Foto y video "Solo en Xavier" en un equipo |
| 2 | `feat-device-access` y `feat-contract-card` → `feat-media-p2p` | Compartir gratis entre PC, tablet y teléfono |
| 3 | `feat-trade-trust` → `feat-media-sale` | Vender, con reserva, retención y disputas |
| 4 | `feat-contract-query` | Consulta sin entregar datos |
| 5 | `feat-share-adviser` | Xavier sugiere; el dueño confirma |

Manda `depends_on` de cada ficha: no empieza hasta cerrar sus dependencias. La fase 1 no depende de la 0. Una ficha es un PR.

### Quién manda en un contrato
Gratis (fases 1 y 2): el nodo del dueño. Pagado (fase 3 en adelante): la cadena, y además el nodo del dueño para cortar al instante. Las fases 1 y 2 no usan la cadena.

## Fase 1: qué quedó construido y qué cambió

Código en `src/media_share/`. Panel: Maloca → Compartir. Todo ocurre en el equipo del dueño; el teléfono solo muestra.

| Diseño de abajo | Fase 1 | Dónde sigue |
|---|---|---|
| Manifiesto firmado con hash por trozo | Solo trozos autenticados: ningún paquete sale del equipo | `feat-media-p2p` |
| Una clave por contrato | Una por archivo; cada permiso la envuelve para un dispositivo | `feat-media-p2p` |
| Pase de 60 s en la URL | No hace falta: cookie `HttpOnly` y permiso comprobado en cada trozo | — |
| Marca de "abierto" al arrancar | La reemplazan dos registros que deben coincidir: base de datos y archivo de permiso | — |
| Vista previa y marca oculta | No | `feat-media-sale` |
| Cambio de dispositivo | No | `feat-media-p2p` |

Rutas reales:

| Ruta | Quién |
|---|---|
| `GET /v2/media`, `POST /v2/media/files`, `PUT …/files/{id}/parts/{n}`, `POST …/files/{id}/finish` | dueño |
| `POST /v2/media/contracts`, `POST …/contracts/{id}/cut`, `/renew`, `/end` | dueño |
| `POST /v2/media/devices/code`, `DELETE …/devices/{id}` | dueño |
| `/media`, `/media/items` y `/media/items/{id}/stream` | dispositivo enlazado |

## Diseño compartido (propuesto)

### Formato `.swalmedia` v1
Un manifiesto y una secuencia de trozos cifrados.

| Campo del manifiesto | Contenido |
|---|---|
| `v`, `pack_id` | Versión e identificador aleatorio |
| `mime`, `size`, `chunk_size`, `chunk_count` | `chunk_size` = 262144 |
| `chunk_hashes` | SHA-256 de cada trozo **cifrado**: se verifica sin tener la clave |
| `preview_hash` | Vista previa, en archivo aparte |
| `owner_id`, `signature` | Ed25519 sobre todo lo anterior |

- Cada trozo: nonce aleatorio de 12 bytes, texto cifrado y etiqueta de 16 bytes. AES-256-GCM.
- Datos autenticados: `swalmedia-v1 | pack_id | índice | chunk_count`. Así falla un trozo movido, ajeno o faltante.
- Una clave nueva por contrato. Compartir con dos personas produce dos paquetes.
- El archivo de referencia es el **ya limpio de metadatos**. Su hash va dentro de lo cifrado: publicarlo permitiría reconocer un archivo ya conocido.
- El contrato guarda el SHA-256 de la clave. Así se puede demostrar que alguien entregó una clave falsa.
- Cifrar otra vez el mismo archivo produce hashes distintos: la red no puede reconocer esa copia.

### Claves
Clave del espacio aislado → envuelve la clave del paquete (queda con el dueño) → se entrega envuelta para la clave de **un dispositivo**, con vencimiento.

Al cortar, el dueño conserva su clave envuelta y deja de prestarla. La destruye solo si el contrato termina o borra el paquete.

Toda entrega de clave pasa por una única función, que comprueba dueño, dispositivo, época, estado, política y aceptación de las condiciones.

El receptor guarda el paquete cifrado en disco y la clave prestada **solo en memoria**. Si reinicia sin conexión con el dueño, no abre hasta volver a pedirla.

### Estados del permiso

| Desde | Evento | Hacia |
|---|---|---|
| vigente | pasa el plazo | vencido |
| vigente | el dueño corta | cortado |
| vencido, cortado | el dueño aprueba, o se paga y la política del contrato lo permite | vigente |
| cualquiera | incumplimiento comprobado | terminado (final) |

Cada cambio sube un número de época. Un permiso con época menor se rechaza. El cambio se guarda en disco **antes** de responder; si no se puede guardar, se responde error y no se sirve nada.

Para que un corte sin guardar no reaparezca al reiniciar, el nodo escribe al arrancar una marca de "abierto" y solo la quita en un cierre limpio sin cortes pendientes. Si al arrancar la encuentra, bloquea todos los permisos hasta que el dueño los confirme. Un apagón también pide esa confirmación.

**Cambio de dispositivo:** el nuevo recibe clave cuando el anterior confirma que borró la suya o cuando esa clave vence. Nunca hay dos activos.

### Rutas propuestas

| Ruta | Quién | Uso |
|---|---|---|
| `POST /v2/media/packs` y `PUT …/{id}/parts/{n}` | dueño | Subir por partes y sellar |
| `POST /v2/media/contracts` | dueño | Crear contrato para una persona |
| `POST /v2/media/contracts/{id}/cut` y `/renew` | dueño | Cortar o renovar |
| `POST /v2/media/contracts/{id}/request` | receptor | Pedir acceso otra vez |
| `POST /v2/media/contracts/{id}/ticket` | receptor | Pase de 60 s ligado a sesión y contrato |
| `GET /v2/media/contracts/{id}/stream?ticket=` | visor | Rango descifrado, `no-store` |
| `GET /v2/media/contracts/{id}/state` | visor | Comprobación cada 0,5 s |

El pase existe porque la etiqueta `<video>` no puede enviar la cabecera de sesión. Junto al pase se entrega una cookie `HttpOnly`, `SameSite=Strict` y limitada a `/v2/media`: cada petición de rango exige que pase y cookie sean de la misma sesión y que la época siga vigente. El pase no se registra en los logs. El visor lo renueva mientras el permiso siga vigente.

### Cuánto tarda un corte

| Situación | Meta |
|---|---|
| Mismo equipo | 1 s. La prueba desechable dio 0,5 s |
| Dos equipos conectados | 15 s. Sin medir |
| Receptor sin conexión, o que bloquea los avisos | Lo que le quede a la clave: 24 h como máximo |

Entre dos equipos, el dueño envía el corte firmado con su época y el receptor pregunta el estado cada 10 s mientras reproduce. Al reconectar, primero se consulta el estado.

### Activación
Compilación con `media-share` y variable `XAVIER_MEDIA_SHARE=beta`, apagada por defecto. Al crearla se declara en `docs/reference/env_vars.toml` y `.env.example`.

## Dispositivos

| Etapa | Cómo | Qué protege |
|---|---|---|
| A. USB | `adb reverse tcp:8006 tcp:8006` y abrir en el teléfono el enlace que crea el panel | Nada nuevo queda expuesto a la red. Es un navegador: no bloquea capturas |
| B. App cliente | Proyecto Android de Tauri que ya existe, enlazada con QR | Canal cifrado y capturas bloqueadas. El video sigue en el PC |
| C. App con nodo | La app guarda el paquete cifrado | Funciona sin el PC hasta que vence la clave |

El token de administrador no se copia al teléfono ni va en el QR. Cada dispositivo tiene su clave y se puede retirar.

### Matriz de pruebas
PC = dueño. Tablet = otra persona, con otra identidad. Samsung = segundo dispositivo de esa persona.

| # | Prueba | Etapa | Se espera |
|---|---|---|---|
| D1 | Foto y video de 1 min desde el PC | A | Se ven en ambos; se puede adelantar |
| D2 | Video grabado con el Samsung, con ubicación | A | Se limpia y se ve en los tres, o se rechaza con un motivo claro |
| D3 | Cortar mientras la tablet reproduce | A, B, C | Se detiene dentro de la meta |
| D4 | Renovar | A, B, C | Continúa en el mismo punto, sin bajar otra vez |
| D5 | Pasar el permiso de la tablet al Samsung, con la tablet conectada y en modo avión | B, C | Nunca abren las dos a la vez; en modo avión el Samsung espera |
| D6 | Captura y grabación de pantalla | B, C | Imagen negra |
| D7 | Atrasar el reloj de la tablet | C | No gana tiempo |
| D8 | Modo avión y reinicio | C | Tras reiniciar no abre |
| D9 | Apagar el PC a mitad del envío | C | Al volver, pide solo lo que falta |
| D10 | Buscar el archivo abierto en el almacenamiento | B, C | No aparece |
| D11 | Redes distintas, Wi-Fi y datos | C | Conecta directo o por relevo; se anota cuál |

### Resultados

| Fecha | Equipo | Prueba | Resultado |
|---|---|---|---|
| 2026-12-24 | Samsung SM-S906E, Android 16, Chrome 159, USB | D1, video de 45 MB | Enlaza, reproduce y adelanta |
| 2026-12-24 | El mismo | D3, D4, foto, HEVC y retirar el equipo | Pasa. Corte en 0,4 s; después responde 403; al renovar siguió en el mismo punto. La primera corrida encontró un error al cortar, ya corregido |
| 2026-12-24 | PC, Chromium 159 | D1, D3, D4, foto y HEVC | Pasa. Corte en 0,18 s; al renovar siguió en el mismo punto |

D2 sigue pendiente: los archivos usados eran de prueba, no grabados con el teléfono.

## Terminado significa
1. Todos los criterios de la ficha con prueba, y cada rechazo con su mutación: se quita el control, la prueba falla, se restaura.
2. `scripts/cargo-agent.sh fmt`, `clippy` y `test`, con pruebas ejecutadas > 0, y las pruebas del panel.
3. Las filas de la matriz que correspondan, con modelo, versión de Android y resultado.
4. Revisión final independiente sin hallazgos críticos ni altos abiertos.
5. El estado de la ficha no se sube a mano.

## Prueba desechable
[`docs/design/media-viewer-poc.mjs`](../../design/media-viewer-poc.mjs) reproduce el corte y la renovación en un navegador. No es código de producto.
