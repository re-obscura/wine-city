<div align="center">

# Levers: what was tried, what it cost, what is closed

### Реестр рычагов: что измерено, что отклонено, что ещё открыто

*Open numbers. Open lab notebook. No hype.*

<br>

[**Правила**](#-правила) &ensp;·&ensp;
[**Реестр**](#-реестр) &ensp;·&ensp;
[**Как добавлять строку**](#-как-добавлять-строку) &ensp;·&ensp;
[**Для субагентов**](#-для-субагентов)

</div>

<br>

Этот файл — **до** любого предложения рычага. Правило простое:

1. Нашёл идею/флаг — сначала `grep` по этому файлу и `journal.md`.
2. **rejected** — не предлагать без нового замера или изменённого кода; в ответе
   назвать причину отказа и источник.
3. **partial** — назвать, что именно не сработало, и что изменилось с тех пор.
4. **active** — сослаться на волну/замер, а не на «должно помочь».
5. Новый эксперимент — новая строка с результатом, даже если провалился.

Дата последней сверки: 2026-12-04.

---

## ▍ Реестр

| рычаг | статус | что измерено | источник |
|---|---|---|---|
| Root-константы draw (`SetGraphicsRoot32BitConstants`) | **rejected** | контракт: игра пишет константы между `Close()` и submit (тест `draw.rs:6542`); root-константы дают старые байты. Плюс лимит 64 dword против 64 КиБ | `docs/lab/abi-constants.md` |
| `VICTORY_PORT_CBV=1` (сырые байты из памяти игры) | **closed, tested live 467; inert** | Gellhorn (RX 7600): `PORT_CBV=1` — 38,8 → 36,6 мс; у нас флаг есть, default off. Волна 467: игра не вышла из меню (30 fps, 4 draws, 1,0 ГБ VRAM), счётчик порта — **0 constant buffers read in place, 30/кадр with no twin heap**, 0 не на 16 байтах. Сырой вид не за что зацепить — выигрыша нет; повтор не оправдан | `runs-2026-12-04.md`; Gellhorn `cb18adf` |
| `VICTORY_TABLE_CBV_SRV=1` (root CBV/SRV ABI) | **parked, tested live 449/461/462/465/466; 473 cold, not a verdict** | 8 261 программ, 19 % CBV. 461 (шаг 2): 993 shaders / 1 316 entries, но prep 127–192 и стоп на 273 с из-за host-копий `shadow::find`. 462 (шаг 1 без `draw.rs`): 0 promoted, стоп на 80 с. 465 (тёплый, split): счётчик «0 promoted» врёт — промоушен активен (322 pipeline, 333 skippable entries, 139 root SRVs), стоп от pipeline book: 3 095 PSO, RSS 24,2 ГБ. 466 (фикс `52a1806`, in-place off): лучшие 5 мин 10,3 / 96,8 при 1 514 draws (prep 77,5) против 445 10,8 / 92,4 при 3 458 — +30 мс prep и вдвое меньше draws, затем стоп на 200 с. 473/473b (холодный старт): 2 626 / `making 458`, 4,45 fps / 225 мс, стоп 263 — холодный старт, не вердикт промоции. Путь структурно верный, цена пока больше выигрыша | `runs-2026-12-04.md` |
| `VICTORY_TABLE_CBV_INPLACE=1` (bind promoted-таблицу в её же буфере) | **off by default, live untested** | in-place bind только при `find_in_place` без host-копии; zero-tail 128 байт (чтения за `size` видят соседей, как консоль). При off — прежний scratch байт-в-байт; `PROMOTED_INPLACE` = 0 | `1dd1437`; тесты table_plan 4, table 22, constant 4, snapshot 2 |
| Убрать descriptor-таблицы совсем | **rejected** | 9 191 таблица/кадр упирается в host-кучу `PORTABLE_VIEWS=1 000 000`; можно только удешевить | `abi-constants.md` |
| Pointer model (каталог указателей за зеркалом) | **95 % в дереве; cap/residency, не fps** | Каталог за зеркалом влияет на лимиты и резидентность, не на fps; 246 таблиц / 824 слота ≈ 1–2 мс. Старое «24 µs/draw» — до `TABLE_SAME`, устарело | `known-issues.md` |
| Flat tax эмуляции (`ask_once`, copies, landing, record) | **ограничение, не рычаг** | GPU не узкое место: 2060 держит 30+ fps; стена — фиксированные 92–97 мс на кадр (445: 10,8 / 92,4; 466: 10,3 / 96,8 при 1 514 draws) плюс ABI дескрипторов | `runs-2026-12-04.md` |
| `VICTORY_TABLE_BATCH`, `TABLE_SAME`, `DYNAMIC_SLAB` | **active** | уже в профиле; дальнейший выигрыш не измерен | профиль |
| `VICTORY_MESH_LAUNCH=1` | **active** | 6,5–6,9 → 9,5–10 fps (волны 350/351), минус ~2 100 dispatch/ожиданий | journal.md |
| `VICTORY_WATCH_ARENA=1` + `VICTORY_WATCH_CHUNK_MB=0` | **active, measured 496; opt-in** | write-watched title reservations are cut from a few large `MEM_WRITE_WATCH` arenas: `ask_once` 12.5 → **8.0 ms**, `GetWriteWatch` 842 → **690** calls; heavy **10.7 / 93** at 3,640 draws against 445 10.3 / 97 at 3,458. Default off; `CHUNK_MB=8` and a 2 GiB allotment both ended in the GPU spin | `24869e9`; waves 490–496 |
| `VICTORY_PREP_THREADS=4` | **active, in profile** | prep 54,8 → 46,8, кадр 104,5 → 97,7, 9,55 → 10,20 fps (392/393, env-only A/B); 445 вместе с `ORDER=0`: 10,8 fps / 92,4 мс; профиль `coldstart/pkg/wine-city-v0.1.0/scripts/wine-city-proton.sh` теперь задаёт 4 (было unset → default в коде 1 — пакетные прогоны шли с 1 потоком) | journal.md; профиль; волна 445 |
| `VICTORY_WC_NO_BACK=1` | **active, partial** | back 17,1 → 9,6 и 6,9 мс; общего fps-выигрыша нет (423/424); код соответствует — `back` включает read_backs+REST, повторять без фикса stale-чтений не стоит | journal.md |
| `VICTORY_FETCH_BATCH_MS` | **rejected, dead setting** | при `FETCH_BATCH=1` ветки сбора под `batch>1` не читаются (`host.rs` 4770–4789) — настройка мёртвая; замер 30.11: `FETCH_BATCH=4` хуже (2–3k draws 128,0 против 103,1 мс) | `host.rs` 4770–4789; journal.md 30.11 |
| `VICTORY_GUARD_LATER=1` + `PORT_GUARD=1` | **closed, tested live 469; GPU spin hang** | у upstream: refresh 93,7→44,0 и 50,0→28,4; protection 62,8→37,5 мс. `port_guard()` снимает единый лок гвардов: 238 faults и 247 refreshes/кадр shared, 2,24 мс ожидания submitting thread; но волна 469 встала на 220 с в GPU spin (100 % GPU, 0 % memory, 34,28 Вт, 1650 МГц) — тот же класс, что 460/453 | `runs-2026-12-04.md`; `watch.rs:2257` |
| `VICTORY_GUARD_HOT=50` (Scorpion) | **closed, tested live 468; no net + hang** | блок, который титул скоро перезаписывает, отдыхает дольше. 10,7 / 93,1 при 2 126 draws (prep 70,1, GPU 0,8, back 18,3) против 445 10,8 / 92,4; стоп на 252 с. Сам порт мерял хуже upstream (45,6 → 47,8 мс) | `runs-2026-12-04.md` |
| raw keyboard input | **ported, default-on, untested** | 30 000 `GetAsyncKeyState`/с, 0,4 ядра; волна 430 | `port-hle` |
| descriptor slot без лока | **ported, default-on, untested** | 0,2 ядра; волна 430 | `port-cpu` |
| `VICTORY_SHARED_PRESSURE=1` | **tested live 451, no net** | давление по DXGI non-local бюджету; live 451 (вместе с `PORT_JOURNAL=1`): 9,6 fps / 104 мс — на этой сцене ничего не дал | `port-cpu`; волна 451 |
| `VICTORY_PORT_JOURNAL=1` | **tested live 451, no net** | журнал раундов порта: `renderer port 7 ... the lane waited 1,67–2,25 ms with the switch, 0,00 without` — ожидание раунда не убрал; 9,6 fps / 104 мс против 10,8 / 92,4 на 445 | волна 451 |
| `VICTORY_MEMORY_CARD_MB` (title memory by address) | **untested A/B** | default 4 ГиБ; #115 — это 32 ГБ RAM + 12+ ГБ карта, у нас 6 ГБ; тест 0/1024/2048/4096 | `shadow.rs`, #115 |
| `VICTORY_LAND_THREADS=3` | **tested here, hang** | Vice-Tay #119: 136,9 → 104,6 мс на 6C/12T; у нас волна 437: 10,2 fps / 98 мс при 3 148 draws против контроля 435 (9,4 / 106,6 при 3 738) — на draw не лучше; HANG 327 с | Vice-Tay; wave 437 |
| `VICTORY_CARD_BUFFERS_MB=1400` + `QUEUE_BATCH_MAX=1024` + `RESIDENT_LATER` + `PROCESS_MEMORY=0` | **partially tested here** | Turing: CPU 84 → 62 %, кадр 77,1 → 74,5 мс на RTX 2060; у нас волна 438 — только `CARD_BUFFERS_MB=1400`: 10,4 fps / 96 мс при 3 084 draws; HANG 335 с; остальная связка не тестировалась | Turing; wave 438 |
| `VICTORY_CARD_AWAKE=0/1` | **no gain** | Didgori: «no gain beyond the noise»; у нас 0 | Didgori README |
| `VICTORY_FILL_TITLE=1` | **no gain** | Didgori: no gain beyond noise | Didgori README |
| `VICTORY_GROUP_PACK` | **no gain** | Turing: часть пассов быстрее, сумма нет | TURING.md |
| `VICTORY_SHADER_OPT` | **untested here** | профиль не задаёт → default 63 в коде; WIDE/LICM/BARRIERS не включены; Turing-числа (GPU 78,4 → 74,8 → 71,0 мс) — чужой форк, нашему WIDE не приписывать | TURING.md; профиль |
| `VICTORY_PORT_CONSTANTS=1` | **active** | 5700X3D: off 14,4 fps, on+clamps 18–19; Turing 2060: off GPU 133→77; у нас A/B 441–445: `ORDER=1` (клэмп каждый indirect после каждой записи шейдера) — 2/2 ханга (~322/333 с), `ORDER=0` — 2/2 прохода по 480 с, 10,4–10,8 fps, картинка целая; `PORT_CONSTANTS=0` — 7,8 fps, −2 fps, порт не выключать; профиль теперь по умолчанию `ORDER=0` | 7b56d2d, TURING; профиль; волны 441–445 |
| `VICTORY_MESH_BATCH=1` | **parked (marginal + unsafe), tested live 452/453** | tested live 452/453: ratio 1,04, hang at 297 s — parked (marginal + unsafe); 452 `CHECK=1` (новый бинарник с фиксом join): 10,6 fps / 94 мс, `launched 2349 dispatches for 2169 records`, без ханга; 453: 9,9 fps / 102 мс, `launched 2390 dispatches for 2491 records` (ratio 1,04), `batch did not take: 0`, HANG at 297 s (no frame 126 s), dump `wave453-hang-gpu.txt`; ранее live 448 did not join (`WHY_PIPELINE_TAKEN`); 447 `CHECK=1`: 1 729 dispatch за 1 729 records, 448: 2 422 за 2 422 (ratio 1,0); 10,3/10,1 fps против 10,8 на 445 | волны 447–448, 452–453 |
| `VICTORY_ASYNC_SUBMIT=1` + `VICTORY_THIN=1` | **tested live 450, no net** | 9,7 fps / 103 мс против 445 (10,8 / 92,4); `THIN`: 26 936 calls in 186,0 ms (all threads); `ASYNC_SUBMIT`: 37,0 submissions in 0,9 presents | 
| `VICTORY_AMBIENT_ALPHA=<multiple>` (Darner #94, `CS_SpatialFilterAlpha`) | **branch-only, tested live 464, no net; off** | флаг живёт только в ветке, в main его нет. Ограничивает свет прозрачных поверхностей/частиц объёмом R11G11B10 `(1,24)`; cold-волна встала на 74 с (трансляции alpha-шейдеров), после warm 1 500 — 8,9 fps / 112 мс = prep 60,6 + GPU 5,0 + back 16,4 (445: 10,8 / 92,4). Лишний volume pass + 66 трансляций; для indoor-сцен оставлен за флагом | `d165a62`; `runs-2026-12-04.md` |волна 450 |
| `VICTORY_POOL_SMALL` (Darner #151, мелкие текстуры шагом 4 KiB) | **inert, parked** | профиль держит `TEXTURE_POOL=0`, поэтому `pool::texture` возвращается до чтения флага; сам пул здесь −8 % fps и +250 MiB. `0` добавляет 64 KiB A/B только при включённом пуле | `35d96d8`; `ports.md` #151 |
| LOD 0.5 / smallCull 2 / ssro 1 / water SSR off | **quality cut, consent needed** | Turing: 106 → 96 мс на RTX 2060; у нас 0.8 в settings.xml | TURING.md |
| non-RT skip / `VICTORY_SKIP_PIPELINES` | **rejected by default** | LITE: −40 мс GPU, но режет сцену; только с согласия | LITE README |
| 1080p output при 720p render | **untested A/B** | 427: host GPU 58–92 мс против 14 на 720p output; возможно, 1080p дорог титулу, не FG | wave 427 |
| Перекрытие prep/GPU/back на 1–2 кадра | **untested** | оценка 98 → 60–65 мс; требует async present, +латентность | lab notes |
| FG: 30-Гц сетка / fill-by-necessity | **rejected by user** | пользователь: всегда фиксированный x2, R-G-R | 2026-12-03 |
| FG: shadow depth 1536×1536 побеждает scene depth | **fix in progress** | `pair rejected: depth 1536x1536 does not match motion 1280x720`; c54b310 принял формат, но выбор кандидата ещё нет | wave 427 |
| `VICTORY_PIPELINE_WAIT_COMPILES`/`WAIT_FREE` | **ported, 459 steady equal; free-only default off (458 start hang)** | upstream #142 (RTX 3090 Ti, prison cell): steady та же, первая минута та же; выигрыш Kajcsi в новых улицах на 4090 — это холодный старт/хитчи, не ровный fps; «24 fps» это не двигает; у нас 458 (`84d0f13`): free-only был on по умолчанию и выкидывал стартовые draws — HANG на 77 с (last 9 draws, no frame 122 с); фикс `65a67a3`: free-only off по умолчанию (`WAIT_FREE=1` включает), как upstream `WAIT_FREE=0: as before`; 459: 10,8 fps / 92,9 мс (49,2 + 10,7 + 15,2), heavy 10,1 / 99 при 3 124 draws, TIMEUP 480 с, мир загрузился — steady равен 445 (10,8/92,4), это cold/hitch-фикс, не steady | VIctory-Neo #142; волны 458–459; `docs/lab/runs-2026-12-03.md` |
| `folded joins #139` | **ported, tests green, live 460 GPU spin at 339 s; parked** | upstream #142: 37.1/37.0 против 37.2/34.7, картинка та же; свёрнутая программа читает joins своих lane-масок, 13 трансляций; закрывает наш падающий тест permlanex16; меняет шейдеры → нужен новый preload; у нас 460 (`df31d90`): 5-мин 10,9 / 92, затем HANG на 339 с (no frame 124 с), GPU 100 %, 0 % memory, 34,6 Вт, 1650 MHz — тот же GPU spin; 459 без folded joins прошла 480 с → триггер — порт #139; откатан из main (`fixes-3dec` → `65a67a3`), ветка `port-folded` сохранена | VIctory-Neo #139/#142; волна 460; `docs/lab/runs-2026-12-03.md` |
| light atlas (`UNFOLDED_BY_DEFAULT=["lightAtlas"]`) | **ported, no measured net on our route** | порт `f7ef890`/`e8e2134`; волна 456: 9,9 fps / 100,5 мс (53,8 + 10,7 + 15,5), heavy 9,5 / 106 при 3 528 draws, TIMEUP 481 с; warm 1 500, `making 0`, ханга нет; на нашем маршруте выигрыша нет — клубы/бары не в 480-с маршруте; порт остаётся: `tested here: no measured net on the route` | `f7ef890`/`e8e2134`; волна 456; `docs/lab/runs-2026-12-03.md` |

---

## ▍ Как добавлять строку

- `рычаг` — точное имя флага/идеи, чтобы `grep` находил.
- `статус` — `active`, `rejected`, `partial`, `untested`, `no gain`, `unsupported`.
- `что измерено` — числа и волна; без числа писать «нет измерения».
- `источник` — файл/коммит/волна.

---

## ▍ Для субагентов

В промпте любого исследования или порта первая строка:

> Сначала прочитай `docs/lab/levers.md` и `docs/lab/journal.md` и не предлагай
> `rejected`/`no gain` без новых доказательств; для `partial` назови, что
> именно не сработало.

---

<div align="center">

*wine-city · measured, not promised*

</div>
