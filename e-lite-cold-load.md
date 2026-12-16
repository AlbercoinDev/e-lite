# e-lite — evaluación de la primera carga en frío (testnet4, Core podado)

Objetivo: medir la experiencia real de la **primera carga de una cartera sin
ningún caché**, con Core podado al máximo. Es el criterio que manda; las
optimizaciones se comparan contra esta línea base.

## Qué significa "sin caché" (condiciones de cada corrida)

1. **Cartera Sparrow nueva desde la misma semilla/xpub** (archivo nuevo, no
   "reload" de `kk`). El wallet DB de Sparrow guarda historial y raw txs; un
   reload no es una carga en frío. Nombre sugerido: `kk-cold-1`, `kk-cold-2`.
2. **Caché rawtx de e-lite vacío**: con e-lite parado,
   `e-lite cache clear --yes` (nunca toca el índice). Confirmar
   `e-lite cache status`.
3. **Proceso e-lite nuevo**: reinicio completo (memoria de bloques, governor
   de Tor, cooldowns y cualificación de proveedores desde cero). El Tor
   gestionado arranca de nuevo; el estado de Tor en `<data-dir>/tor/` puede
   persistir, pero los circuitos son nuevos.
3b. **Sparrow cerrado del todo antes de limpiar** (no basta cerrar la
   cartera): si Sparrow sigue abierto, reconecta solo al arrancar e-lite,
   se re-suscribe a los scripts de la cartera anterior y **dispara la
   precarga de bloques**, que llena el caché antes de la corrida (visto en
   1-a: 161 encolados / 77 hechos en 90 s sin abrir cartera). Orden correcto:
   cerrar Sparrow → parar e-lite → vaciar caché → arrancar e-lite → esperar
   proveedores → abrir la cartera nueva.
4. **Core**: el mismo, podado (no se toca). Anotar `pruneheight`.
5. **Page cache del índice**: opcional; no es el cuello de botella (las
   lecturas de historial son de ~106 µs). No hace falta root para la medición.
6. **Red**: anotar la hora y que los proveedores públicos de testnet4 son
   escasos; repetir cada variante 2 veces si el tiempo lo permite.

## Métricas de cada corrida

- Tiempo de pared de Sparrow: desde "loading history" hasta terminar.
- `wallet session` del log: duración, histories, tx.get (avg/max), batches,
  cache hits/puts/fetch, failed.
- `tx.get` por camino: local, cache, txid, block (nº, suma, media, máximo).
- `wallet block` por motivo: `txid_operators_insufficient`,
  `txid_head_start_elapsed`, etc.
- `prefetch` (queued/done), `tor_governor` (picos, esperas, timeouts),
  `rawtx.qualification` (operadores listos).
- Bytes externos (bloques por P2P/Esplora) y nº de streams.
- Errores `-32000` y causa.

Guardar: `/status --json` antes/después, `e-lite.log`, `wallet-monitor.log`,
y la hora local/UTC de Sparrow.

## Variantes (en orden)

| # | Configuración | Qué prueba |
|---|---|---|
| 0 | Defaults: `balanced`, `prefetch_history_blocks=0` | Línea base en frío |
| 1 | `prefetch_history_blocks=16` | Precarga en paralelo de bloques del historial |
| 2 | `prefetch_history_blocks=32` | Más ventana de precarga |
| 3 | `prefetch_history_blocks=256` | Equivalente al modo bloque (máxima agrupación) |
| 4 | 1 + `advertise_electrumx_compat=true` | Batches JSON-RPC de Sparrow |
| 5 | 1 + `tor_streams=16` (`max_parallel_fetches=24`) | Más paralelismo Tor |
| 6 | `privacy.preset=fast` + 1 | 1 decoy, 2 operadores (menos caídas a bloque) |
| 7 | `path=block` / `privacy.preset=max` | Solo bloques, sin txid; agrupación total |

Cada variante se mide con una cartera nueva y el caché vacío. La línea base
(0) ya tiene una referencia de 499 s / 8m19s, pero esa sesión no está
garantizada como fría (Sparrow pudo reutilizar su DB y la wallet `kk` ya se
había cargado antes); hay que repetirla con `kk-cold-1`.

## Resultados (2026-12-09, testnet4, Core podado, cartera nueva cada vez)

| Corrida | Config | Operadores txid | Pared | txid | bloque | joined | cache |
|---|---|---:|---:|---:|---:|---:|---:|
| 0-a | defaults | 2 | 709 s | 55 / 176 s | 63 / 361 s | — | 147 |
| 0-b | defaults | 3 | 620 s | 46 / 160 s | 81 / 453 s | — | 138 |
| 1-a | prefetch 16 (con Test Connection) | 3 | 285 s | 29 / 103 s | 34 / 175 s | ? | 207 |
| 1-b | prefetch 16 (limpia) | 3 | **254 s** | 23 / 69 s | 21 / 85 s | 36 / 92 s | 138 |
| 4-a | prefetch 16 + batches | 3 | 261 s | 47 / 301 s | 22 / 203 s | 197 / 1315 s | 1 |
| 5-a | prefetch 16 + tor_streams 16 | 3 | 296 s | 11 / 41 s | 26 / 138 s | 28 / 111 s | 148 |
| 7-a | path=block + prefetch 16 | 0 (solo bloques) | 267 s | — | 31 / 153 s | 39 / 108 s | 129 |
| 7-b | path=block, prefetch auto 256 | 0 (solo bloques) | 257 s | — | 34 / 144 s | 46 / 107 s | 121 |

**Ganadoras (empate técnico 254-267 s):**

| Config | Pared | Bloques externos | txid fuera |
|---|---:|---:|---|
| `prefetch_history_blocks=16` (modo tx por defecto) | 254 s | 164 | sí |
| `path=block` + `prefetch_history_blocks=16` | 267 s | 161 | **no** |
| `path=block` (prefetch 256 por defecto) | 257 s | 403 | **no** |

Recomendación: **`path = "block"` + `prefetch_history_blocks = 16`**. Misma
velocidad que el resto, máxima privacidad (ningún txid sale) y un 60 % menos de
tráfico que el modo bloque por defecto. Para "cero knobs", `path=block` a secas
da 257 s pero descarga 403 bloques (~600 MB) en vez de 161 (~240 MB).

**Notas:**

- Batches (4-a): no mejora y multiplica las peticiones externas (419 vs 177). Descartado.
- 16 streams (5-a): el governor llegó a peak 16 sin pausas, pero hubo 59
  descargas de precarga abortadas y 11 Esplora abortadas; 296 s, peor.
  El Tor de casa se satura por encima de 8. Descartado.

- La precarga baja la primera carga de **620-709 s a ~254 s (−59 %)**.
- Prefetch: 177 bloques encolados y hechos; `block_in_flight` 48 (la petición de la
  wallet se une a la descarga en curso en vez de duplicarla).
- La carga es **serie**: suma de latencias ≈ pared. Lo que queda son 80 accesos
  externos; el límite es el caudal de Tor bajando bloques y las sesiones txid
  de 1 item.
- El "pared" se mide hasta la última `tx.get`, no hasta el cierre de la conexión
  (Sparrow la mantiene abierta y el cierre depende de cuándo se para e-lite).

## Qué se decide con esto

- Si la precarga de bloques (1/2) baja la carga a un rango aceptable, es un
  cambio de configuración (opt-in ya implementado), sin tocar disco: los
  bloques van a memoria y las txs al caché rawtx (256 MiB, puede ser tmpfs).
- Si las sesiones txid siguen en 1–2 items, el siguiente paso es agrupar en
  `el-rawtx` (ventana corta / llenar `session_size`) para reducir circuitos.
- Privacidad: la precarga de bloques adelanta el conjunto de bloques del
  historial; sigue debiendo 1 decoy por descarga real. Es opt-in y hay que
  decidir si se asume en mainnet.
