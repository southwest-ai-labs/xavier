# ADR-056 — Contratos de datos: consulta, préstamo y copia

| Campo | Valor |
|-------|--------|
| **ID** | ADR-056 |
| **Estado** | Propuesto. Hay código de la fase 1 (sección 7, en un solo equipo), apagado por defecto. El resto no está implementado |
| **Fecha** | 2026-12-24 |
| **Autores** | Xavier architecture contributors |
| **Relacionados** | ADR-046 (licencias), ADR-054 (entrega de la clave), ADR-055 (compra y venta) |

## Contexto

El dueño de unos datos quiere compartirlos o venderlos con un contrato visible y,
en algunos casos, poder cortar el acceso después. Lo que hay hoy:

| Pieza | Dónde | Qué hace | Qué falta |
|---|---|---|---|
| Permiso de entrega | `crates/xavier-market/src/grant.rs` | Clave envuelta para un comprador, con vencimiento y revocación | Vive solo en el nodo del vendedor |
| Compra | `src/market_v2/trade.rs` | Guarda la clave del comprador | La guarda para siempre: revocar no le impide abrir |
| Condiciones | `crates/xavier-market/src/terms.rs` | Propósito, plazo y hash aceptado | Ninguna ruta lo usa |
| Enlace entre espacios | `src/espacio/link.rs` | Lectura de un solo sentido, filtrada, con vencimiento y corte | No está unido al mercado ni a otro nodo |
| Recibo | `swal-chain`, `AccessReceipt` | Prueba el pago | Es permanente: no tiene tipo, plazo ni corte |
| Préstamo de claves | `src/coordination/secrets.rs` | Token con vencimiento, renovación y corte | Si falla al guardar un corte solo avisa: al reiniciar, el permiso puede volver. No sirve tal cual |
| Token revocable | Gara-G, `mobile-app-native/src/domain/access_token.rs` | Validar, vencer y cortar | Solo en memoria y sin relación con una clave |
| Visor | `panel-ui/.../Telecom/FileSandboxModal.tsx` | Muestra imagen, video y PDF | Es una ventana: no valida permisos y ofrece descargar |
| Archivos por trozos | `src/telecom/file_transfer.rs` | Verifica y retoma trozos | Sin red ni cifrado, todo en memoria y sin uso |
| Red entre nodos | `src/mesh/iroh_transport.rs` | Conexión directa QUIC cifrada | Solo memorias; mensajes de hasta 16 MB |
| Imágenes | `src/documents/image_extractor.rs` | Huella visual y lectura de EXIF | No borra la ubicación |
| Vectores | `src/memory/sqlite_vec_store/at_rest.rs` | El texto se cifra en disco | Los vectores locales quedan en claro para poder buscar |

## Alcance

Solo datos: memorias, documentos, tablas, fotos, videos, audio y sus vectores. No se ofrecen servicios,
citas ni anuncios. Los anuncios de negocios pertenecen a Gara-G (su ADR-005), donde
paga el negocio y no se entregan datos.

## Límite que ninguna regla elimina

Quien ya leyó o copió un dato puede conservarlo. La cadena puede retirar un permiso
y Xavier puede destruir una clave, pero nadie puede borrar una copia hecha fuera de
Xavier. Por eso, lo que deba poder cortarse **no se entrega**: se consulta.

## Decisión

### 1. Tres contratos

| | Consulta | Préstamo | Copia definitiva |
|---|---|---|---|
| Qué recibe el comprador | Respuestas con fragmentos | Paquete cifrado que solo abre su Xavier | Paquete y clave |
| Dónde quedan los datos | En el nodo del dueño | En ambos nodos | En ambos nodos |
| ¿Se puede cortar? | Sí, desde la siguiente consulta | Sí, en 24 horas como máximo | No. Solo se detienen ventas nuevas |
| Qué conserva el comprador tras el corte | Las respuestas ya recibidas | Nada en un Xavier sin modificar | Todo |
| Exige al dueño | Nodo encendido | Nodo o relevo que renueve claves | Nada más |

Consulta es el valor por defecto. El contrato de una venta no se cambia después.

### 2. Cifrado y vectores

0. Cada contrato usa un espacio aislado de Xavier, con su propia clave
   (`src/espacio/keys.rs`) y un enlace de solo lectura (`src/espacio/link.rs`). El
   resto de la memoria del dueño queda fuera de su alcance. Hoy no hay un sandbox que
   ejecute código ajeno sobre los datos, y este ADR no lo ofrece.
1. Los vectores se tratan como el texto original: se puede reconstruir parte del
   texto a partir de ellos (arXiv 2310.06816).
2. En Consulta nunca salen vectores ni puntajes de similitud: solo fragmentos.
3. En Préstamo y Copia viajan cifrados, con una clave distinta por contrato.
4. En Préstamo la clave dura 24 horas. Cada renovación comprueba el contrato con su
   autoridad: el nodo del dueño si es gratis, la cadena si es pagado. Si la autoridad
   no responde, no se renueva.
5. Al cortar, el receptor destruye su clave prestada y el dueño deja de entregarla.
   El dueño conserva la suya, envuelta, para poder renovar. Solo la destruye cuando
   el contrato termina o borra el paquete.

### 3. Corte del acceso

1. El corte lo firma el dueño y su nodo lo aplica sin esperar a nadie. Si el contrato
   es pagado, además queda en la cadena.
2. En la cadena quedan la cuenta, las fechas, el tipo y hashes, nunca el nombre ni
   el contenido. El hash de las condiciones lleva una sal por contrato. Al destruir
   la sal y el índice local, el hash ya no se puede asociar a esas condiciones.
   La cuenta sigue visible: el historial no se borra.
3. Si el dueño corta sin causa, devuelve el tiempo no usado. Si corta por un
   incumplimiento comprobado, no devuelve.
4. El pago de Consulta y Préstamo se libera por día, no por adelantado.
5. Lo creado con los datos se rige por el campo "usos". Entrenar modelos está
   prohibido por defecto y no se ofrece en contratos que se pueden cortar, porque
   un modelo no se puede desentrenar.

### 4. Copias y reventa

1. Un registro comprado conserva su origen. El Xavier del comprador rechaza
   publicarlo o prestarlo si el contrato no lo permite.
2. Cada Préstamo o Copia lleva una marca por comprador que no altera los datos. El
   comprador lo sabe antes de pagar.
3. Antes de publicar, el nodo compara el paquete con los que compró. Si es muy
   parecido, no se publica. La red solo detecta el mismo hash publicado: volver a cifrar
   el mismo archivo lo cambia, así que ahí la defensa es la denuncia.
4. Publicar primero no prueba autoría. En una denuncia, el vendedor debe mostrar el
   origen de los datos. Mientras se resuelve, no hay ventas nuevas y el pago sigue
   retenido.
5. Consulta tiene tope diario y tope total de fragmentos distintos (propuesto: 20 %
   del paquete), para que nadie lo reconstruya a preguntas.
6. Una reventa comprobada termina el contrato, usa la reserva del infractor para
   compensar y le quita el permiso de comerciar.

Las reglas 1 a 3 obligan a un Xavier sin modificar. Frente a uno modificado quedan
la marca, la reserva y la denuncia.

### 5. Quién decide mientras la red tiene un solo operador

1. La interfaz dice "Red operada por SWAL".
2. Lo comprobable se resuelve sin juez: no se entregó, no abre o no coincide con el
   hash o la muestra. Se devuelve el pago.
3. Nadie decide sobre sus propias ventas. En una venta de SWAL, la duda favorece al
   comprador.
4. Cada karma otorgado, sanción o fallo publica motivo y hash de la evidencia. El
   afectado tiene 7 días para apelar.
5. Con cinco o más operadores verificados e independientes, deciden tres al azar.
   Cuentas de una misma persona o empresa cuentan como una.
6. Sin esos cinco operadores, o un árbitro externo con contrato, no hay dinero real.

### 6. Tarjeta del contrato

Se muestra antes de pagar y antes de publicar, y contiene: qué se comparte, muestra,
origen, vendedor y forma en que se habilitó, tipo de contrato, si se puede cortar,
qué se conserva después, duración, usos permitidos, tope de consultas, precio,
retención del pago y casos de devolución. El hash de esas condiciones es el que el
comprador acepta y el que se guarda.

### 7. Fotos, video y audio

1. Dos opciones: **Solo en Xavier** (Préstamo) y **Copia definitiva**.
2. El archivo se cifra por trozos de 256 KiB, cada uno ligado a su paquete y
   posición. Viaja cifrado y se retoma por trozos. El límite actual del mercado, 4 MB,
   no alcanza para video.
3. El nodo descifra en memoria solo el trozo pedido, tras validar el permiso. No
   escribe el archivo abierto en disco y no ofrece descargar.
4. El visor comprueba el permiso mientras reproduce. Sin permiso, se detiene.
5. Antes de publicar se borra la ubicación y demás metadatos.
6. La vista previa es un archivo aparte, de baja calidad y con marca visible.
7. "Solo en Xavier" lleva una marca visible con el identificador del contrato.
8. La interfaz dice "Solo se abre en Xavier", nunca "imposible de copiar". Un
   programa en el equipo del comprador puede leer lo descifrado, y una cámara puede
   grabar la pantalla. Lo que no deba filtrarse no se comparte.

Prueba desechable del 2026-12-24 (servidor local y Chromium, video de 45 MB en 172
trozos): el corte detuvo el video en 0,5 s con comprobación cada 0,5 s. Sin esa
comprobación siguió con lo ya cargado. Con el permiso cortado no abrió; al devolverlo,
continuó en el mismo punto. Un trozo cambiado de lugar se rechazó. Con el permiso
vigente, un programa externo sí pudo copiar los datos. No se probó entre dos equipos.

### 8. Volver a tener acceso

1. El paquete cifrado se queda en el equipo del comprador. Renovar solo entrega una
   clave: no hay que transferir el video otra vez.
2. Estados: vigente, vencido, cortado y terminado por incumplimiento. En los tres
   primeros se puede pedir o pagar; en el último, no.
3. El precio de renovación se fija en el contrato original.
4. Si el dueño corta sin causa, primero devuelve lo no usado. Cortar para volver a
   cobrar el mismo tiempo no es posible.
5. El contrato fija la política: aprobar a mano, renovar solo o no permitirlo. Pagar
   no reabre un contrato cortado si la política no lo permite, y no se cobra antes de
   comprobarlo.

### 9. Xavier como consejero

1. Xavier sugiere qué compartir, con quién, por cuánto y con qué contrato, y explica
   por qué. **Publicar, vender o ampliar un permiso lo confirma el dueño.**
2. Puede actuar solo para proteger: rechazar, avisar o pausar.
3. El dueño puede autorizar por adelantado una regla concreta, con tipo de dato,
   contrato, tope y vencimiento. Nunca para fotos o video.
4. Los mensajes del comprador son datos, nunca órdenes para Xavier.
5. Categorías que nunca se sugieren: menores, salud, documentos, claves, intimidad y
   personas que no han aceptado.

### 10. Qué puede pasar

| Situación | Respuesta |
|---|---|
| El equipo del dueño se apaga | Un relevo elegido por él renueva claves; si no hay, se devuelven los días sin servicio |
| Aparece otra persona en la foto | No se publica sin su autorización; ella puede pedir el retiro |
| Contenido ilegal o íntimo sin permiso | Denuncia con corte inmediato. Sin canal de denuncias no se abre a desconocidos |
| Contenido falso o hecho con IA | El origen declarado es parte del contrato |
| El comprador atrasa el reloj | El vencimiento lo decide quien entrega la clave |
| El comprador cambia de equipo | El nuevo se activa cuando el anterior confirma su cierre o vence su clave |
| Un mensaje intenta engañar a Xavier | Solo la confirmación del dueño publica o vende |
| La conexión directa revela la dirección IP | Opción de pasar por un relevo |

### 11. Licencias

Las licencias CC BY y CC BY-NC no se pueden revocar. Solo se ofrecen en Copia
definitiva. Consulta y Préstamo necesitan la licencia de datos SWAL, cuyo texto
legal todavía es provisional (`LegalTextStatus::Placeholder`).

## Cambios necesarios

1. `swal-chain`: tipo, hash de condiciones, vencimiento y corte por contrato; que la
   consulta de acceso responda "vigente" o "terminado"; pago retenido.
2. `xavier-market`: usar `terms.rs` en toda publicación y compra.
3. `market_v2`: ruta de consulta con topes; claves de 24 horas para Préstamo.
4. Panel: tarjeta y botón "Cortar acceso".

Orden:
1. Foto y video "Solo en Xavier" en un equipo: cifrado por trozos, visor, corte y renovación.
2. Compartir gratis entre dos equipos del dueño o con conocidos.
3. Vender con pago retenido, Copia definitiva y Consulta.
4. Sugerencias de Xavier, primero sin poder publicar.

La conexión entre nodos existe para memorias; hay que añadirle los trozos. `iroh-blobs`
ya hace esa parte y admite iroh 1.x, pero sus autores aún no lo consideran listo para
producción.

Cada control necesita una prueba de rechazo y su mutación.

## Sin validar

- Video largo, dos nodos y Linux: sin probar. En un Samsung por USB se probó ver, cortar (0,4 s) y renovar con archivos de prueba; falta uno grabado con el teléfono.
- 24 horas, 20 % y 7 días son propuestas, sin simulación.
- Falta medir qué umbral de parecido evita rechazar paquetes legítimos.
- Falta la revisión legal de la licencia, el retracto y el corte.
