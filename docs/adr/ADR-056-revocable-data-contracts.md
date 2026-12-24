# ADR-056 — Contratos de datos: consulta, préstamo y copia

| Campo | Valor |
|-------|--------|
| **ID** | ADR-056 |
| **Estado** | Propuesto. Nada de esto está implementado |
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
| Vectores | `src/memory/sqlite_vec_store/at_rest.rs` | El texto se cifra en disco | Los vectores locales quedan en claro para poder buscar |

## Alcance

Solo datos: memorias, documentos, tablas y sus vectores. No se ofrecen servicios,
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
4. En Préstamo la clave dura 24 horas. Cada renovación comprueba el contrato en la
   cadena. Si la cadena no responde, no se renueva.
5. Al cortar, los dos nodos destruyen la clave de ese contrato.

### 3. Corte del acceso

1. El corte lo firma el dueño y queda en la cadena. En Consulta, su nodo deja de
   responder sin esperar a la cadena.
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
   parecido, no se publica. La red solo detecta copias idénticas.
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

### 7. Licencias

Las licencias CC BY y CC BY-NC no se pueden revocar. Solo se ofrecen en Copia
definitiva. Consulta y Préstamo necesitan la licencia de datos SWAL, cuyo texto
legal todavía es provisional (`LegalTextStatus::Placeholder`).

## Cambios necesarios

1. `swal-chain`: tipo, hash de condiciones, vencimiento y corte por contrato; que la
   consulta de acceso responda "vigente" o "terminado"; pago retenido.
2. `xavier-market`: usar `terms.rs` en toda publicación y compra.
3. `market_v2`: ruta de consulta con topes; claves de 24 horas para Préstamo.
4. Panel: tarjeta y botón "Cortar acceso".

Orden: Copia definitiva con pago retenido, Consulta y, al final, Préstamo. Consulta
entre equipos distintos necesita una conexión entre nodos que el mercado no tiene.

Cada control necesita una prueba de rechazo y su mutación.

## Sin validar

- 24 horas, 20 % y 7 días son propuestas, sin simulación.
- Falta medir qué umbral de parecido evita rechazar paquetes legítimos.
- Falta la revisión legal de la licencia, el retracto y el corte.
