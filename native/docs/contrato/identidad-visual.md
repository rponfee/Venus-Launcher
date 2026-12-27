# Contrato: identidad-visual

# Identidad visual para el Modo Rendimiento (ROOT = fuente/)

Fuente de verdad: `design-system/venus-launcher/MASTER.md` y el primer `:root` de `src/renderer/styles/main.css:24-142` (abrev. M). Tema por defecto: oscuro, acento `venus`, fondo `stars` (`src/renderer/js/a11y/appearance-logic.js:46-50,74`).

## 1. Color
| Rol | Valor | Línea |
|---|---|---|
| Fondo | #0c0705, #120b08; ventana antes de pintar #100906 | M:27-28; `src/main/main.js:110` |
| Superficie | #1b130e, #231912, #2c2017, #382a1e; elevada #261b13 | M:29-33 |
| Borde | rgba(255,196,120, .09/.18/.32) ≈ #302318/#443321/#644c30 sobre superficie; hover de fondo .06 | M:38-42 |
| Texto | #fff3e3; secundario #d4bfa8 | M:45-46 |
| Muted | #ad9781; tenue #9b8773 | M:47-48 |
| Acento | #f29a2e; hi #ffc562; lo #d9761c; deep #9b4512; tinta sobre acento #2b1405; crema (títulos) #ffe6b0; wash 12 %, línea 38 % | M:51-59 |
| Peligro | #e5544b; texto #f07a70; wash 13 %, línea 45 % | M:70-73 |
| Éxito | #36c25a; texto #8ee6a5; wash 13 %, línea 38 % | M:62-65 |

Loaders (`src/renderer/js/ui.js:500-510`): vanilla #5fae4d, fabric #dbb98d, forge #6f8cff, neoforge #ff8a3d, quilt #b884f0.
Fondo espacial: radiales de acento sobre #0c0705 (M:226-233) y estrellas cuadradas de 1-2 px, una cada 9000 px² (`src/renderer/js/app.js:614-638`).

## 2. Tipografía
- **Outfit** (todo el texto; 400-800) y **Pixelify Sans** (títulos, cifras, marca y JUGAR; 500-700) (M:7-19,96-98; MASTER.md:53-54).
- Archivos: `src/renderer/assets/fonts/outfit-latin-{400,500,600,700,800}-normal.woff2` y `pixelify-sans-latin-{500,600,700}-normal.woff2` (8-14 KB c/u), copia de `node_modules/@fontsource/{outfit,pixelify-sans}/files/` (ahí también .woff; no hay TTF/OTF). Solo subconjunto latino.
- Licencia SIL OFL 1.1 (`node_modules/@fontsource/outfit/LICENSE`, `.../pixelify-sans/LICENSE`). App: MIT (`package.json:8`).
- Escala 12/13/14 (base)/16/18/20/30 px, interlineado 1.45 (M:99-105,150).

## 3. Radios, espaciado, medidas
- Radios 6/8/12/18/24/999; botones y campos 10 (M:82-87,427).
- Espaciado 4·8·12·16·20·24·32·48 (M:108-115). Controles 38/30/46 px; botón de ícono 36 (M:118-120,355).
- Sombras 0 10px 30px rgba(0,0,0,.45) y 0 4px 14px rgba(0,0,0,.35) (M:88-89). Movimiento 120/180/260 ms (M:134-136).
- Ventana 1300×820, mínimo 1040×680, sin marco (`src/main/main.js:103-107`); barra de título 34 px, menú lateral 262 px (M:140-141).

## 4. Marca
- Planeta pixel-art naranja/oro con remolino y contorno oscuro, PNG RGBA transparente.
- `build/icon.png` 512², `build/icon-mac.png` 1024², `build/icon.ico` con 16/24/32/48/64/128/256 (`package.json:64-112`).
- `src/renderer/assets/logo-64.png` 64², `logo-256.png` 256², `logo.png` 640² (el del héroe).
- `src/renderer/assets/venus/planet-{venus,mars,neptune}.png` 1254² (1,5-2 MB c/u): Inicio no los usa.
- Wordmark (M:271-275; `src/renderer/index.html:34-40`): logo 52 px con brillo de acento; "VENUS" Pixelify 700 24 px, degradado vertical crema → acento → acento-lo; debajo "LAUNCHER" Pixelify 12 px, tracking .32em, muted.

## 5. Botón JUGAR (`.play-btn`, M:475-492)
- Alto 64, padding horizontal 44, radio 14; Pixelify 700 26 px, tracking .12em, mayúsculas (`src/renderer/styles/pages/home.css:27`); ícono play relleno 26 px, separación 14. Texto "Jugar" (`src/renderer/i18n/es/home.js:10`).
- Fondo: degradado vertical #ffcf79 → #f29a2e (50 %) → #d9761c; borde 2 px #ffdc99; texto #2b1405.
- Sombra de tecla 0 5px 0 #9b4512, brillo 0 10px 30px de acento al 40 %, luz interior 0 2px 0 rgba(255,255,255,.45).
- Hover: brillo 1.08. Presionado: baja 3 px, sombra dura de 2 px. Deshabilitado: grayscale .6 + brightness .8.
- Detener (`.stop`): degradado #f07a70 → #e5544b → #b5433c, sombra dura #6e2a25, texto #2d1310.
- Preparando (`src/renderer/js/pages/home.js:577-631`; home.css:60-66): deshabilitado, spinner 22 px y "Preparando" a 20 px; debajo barra de 6 px (pista #382a1e, relleno #d9761c → #ffc562, M:690-691), porcentaje #ffc562 y detalle muted.

## 6. Tarjeta de instancia (`.inst-card.vs-card`)
M:820-834; `src/renderer/styles/pages/versions.css:26-40`; armado en `src/renderer/js/pages/versions/list.js:108-146`.
- Grilla auto-fill minmax(260px, 1fr), separación 16. Tarjeta: radio 16, padding 16, separación interna 12, borde 1 px (9 %), fondo degradado vertical #261b13 → #1b130e. Hover: borde 32 %, sube 2 px, sombra chica. En juego: borde verde 38 % con halo.
- Arriba: ícono 44×44 radio 11; nombre 15 px/700 con elipsis; "Minecraft {versión}" 13 px muted. Sin imagen, el ícono es la inicial en Pixelify 700 20 px blanca sobre degradado a 135° del color del loader (`ui.js:530-541`).
- Badges: 22 px, radio 6, 12 px/600. El de loader: fondo color 16 %, borde 35 %, texto color 70 % + blanco, cuadradito 7 px (M:598-612).
- Pie con borde superior: tiempo jugado y última vez (13 px muted) + botón `.btn.sm.tonal` (30 px, radio 8, fondo wash, borde línea, texto #ffc562) con ícono play; si corre, `.btn.sm.danger` (list.js:43-79; M:445,451,461).

## 7. Inicio
`src/renderer/js/pages/home.js`, `home/layout.js`, `styles/pages/home.css`.
- Cáscara: grilla 262 px | 1fr, filas 34 px | 1fr (M:237). Menú lateral: marca, navegación y pie con chip de cuenta (avatar 32 px radio 7, nombre 13 px/600, tipo "Microsoft" u offline 12 px muted; `app.js:331-341`, M:341-351) + ajustes. Sin cabezas de jugador el avatar es `logo-64.png` (`ui.js:550-553`).
- Héroe (M:798-809; home.css:15-31): radio 24, padding 32, alto mínimo 264, borde 18 %, radial de acento 22 % a la derecha sobre degradado a 120° #261b13 → #120b08; `logo.png` a 360 px asomando por la derecha, girando en 60 s. Contenido (hasta 70 %/660 px, separación 12): saludo Pixelify 15 px #ffc562 en mayúsculas → nombre de la instancia Pixelify 700 40 px crema → badges → meta 13 px (tiempo jugado, última vez, partidas) → JUGAR + selector de instancia (ícono 40, nombre 700, "N instancias", chevron; radio 12; M:810-818) + dos botones de ícono → estado (píldora verde "En juego hace…" o aviso "Agregá una cuenta") (home.js:646-728).
- Sin instancias: "Tu universo de Minecraft" y botón CREAR (home.js:653-671).
- Debajo, bloques quick/worlds/featured/screenshots/news/server/friends/stats/tips (`home/layout.js:8-12`): fuera del MVP.

## 8. Mínimo para que se vea igual
Fondo con estrellas fijas, marca, héroe con JUGAR, tarjetas de instancia, chip de cuenta y "Modo Calidad" como `.btn` normal (38 px, radio 10, fondo #2c2017, borde 18 %, 14 px/600; M:425-433): JUGAR queda como único primario (MASTER.md:82-83).

## Riesgos
- **Las fuentes solo existen en WOFF2/WOFF y en subconjunto latino**: En `src/renderer/assets/fonts/` y en `node_modules/@fontsource/{outfit,pixelify-sans}/files/` no hay TTF/OTF. Los motores de texto habituales en Rust (fontdue, ab_glyph, cosmic-text, los de egui/iced/slint) cargan TTF/OTF, así que hay que descomprimir WOFF2 a TTF en el build o traer los TTF originales (misma licencia OFL). Además el subconjunto es solo latino (unicode-range U+0000-00FF y pocos más, `node_modules/@fontsource/outfit/400.css:18`): nombres de instancia o de cuenta en cirílico, CJK, etc. necesitan una fuente de respaldo del sistema.
- **Falta el texto de licencia OFL de Outfit y Pixelify Sans en el árbol de la app**: `src/renderer/assets/fonts/licenses/` solo trae las licencias de las fuentes decorativas de `names/`; no hay archivo para Outfit ni Pixelify Sans. La OFL 1.1 exige distribuir el aviso de copyright y la licencia junto con las fuentes: el binario Rust debe incluir los textos de `node_modules/@fontsource/outfit/LICENSE` y `node_modules/@fontsource/pixelify-sans/LICENSE`.
- **El usuario real no usa el tema por defecto**: En el `data/settings.json` real, `appearance` tiene las claves `background`, `wallpaperId`, `accent`, `customColor` (todas string) y hoy `accent` es `custom` y `background` no es `stars` (no copio los valores). El modo Calidad re-ancla toda la paleta al acento elegido en OKLCH y tiñe los neutros (`src/renderer/js/a11y/engine.js:181-264`, `src/renderer/js/appearance.js:338-346`). Si el launcher Rust usa la paleta fija de Venus, a este usuario los dos modos le van a quedar con colores distintos; replicar el motor de temas completo es bastante trabajo.
- **Varios efectos CSS no tienen equivalente nativo barato**: La paleta depende de `color-mix()`, colores con alfa sobre fondos variables, degradados radiales, `backdrop-filter: blur(6px)` en las tarjetas (M:392), `drop-shadow` con brillo en el logo (M:273), texto con degradado (`.brand-name`, M:274) y sombras múltiples en JUGAR (M:479). Hay que precalcular colores planos (en la spec van los principales ya mezclados) y simplificar o descartar blur y brillos; los hex mezclados son aproximaciones sobre `--surface`, no valores del código.
- **Imágenes y animaciones contra el objetivo de 40-80 MB**: Decodificadas en RGBA, `logo.png` (640²) ocupa ~1,6 MB y cada `planet-*.png` (1254²) ~6,3 MB; `build/icon-mac.png` (1024²) ~4 MB. Conviene usar `logo-256.png` (o reescalar una vez) y no embeber los planetas grandes. El planeta del héroe gira continuamente (60 s, M:803) y las estrellas titilan (`src/renderer/js/app.js:632-638`): eso fuerza repintado constante; en modo Rendimiento deberían quedar fijos, como ya hace el modo liviano (`app.js:647-648`).
- **Íconos sin archivos propios**: Los íconos (play, stop, folder, settings, chevron…) son fragmentos SVG de Lucide embebidos como cadenas en `src/renderer/js/ui.js:46-67`; no hay PNG/SVG sueltos. El launcher Rust tiene que copiar esos trazos y dibujarlos como paths, o sumar un rasterizador SVG (más peso de binario y RAM).
- **Íconos de instancia y avatares pueden requerir red**: `instanceIcon` solo muestra imagen cuando `inst.icon` es una URL http(s) (`ui.js:531-533`) y las caras de jugador salen de mc-heads.net solo si el usuario activó esa opción de privacidad (`ui.js:543-553`). Para el MVP lo seguro es la inicial sobre el color del loader y `logo-64.png` como avatar; descargar imágenes agrega red, caché y memoria, y debe respetar el ajuste de privacidad.
- **Modos de accesibilidad e idioma no cubiertos**: El modo Calidad aplica daltonismo, alto contraste, escala y movimiento reducido (MASTER.md:122; el settings real tiene `a11y.colorblind` y `a11y.cvdStrength`) y traduce a 10 idiomas (`src/renderer/i18n/`: de en es fr it ja ko nl pl pt; clave `language` en settings). Un launcher nativo con colores y textos fijos en español no respeta esas preferencias; japonés y coreano además no entran en las fuentes incluidas.

## Dudas abiertas
- ¿El Modo Rendimiento usa siempre el tema Venus por defecto o debe leer `appearance.accent` / `customColor` / `scheme` de settings.json (como mínimo el color de acento) para parecerse a lo que el usuario ve en Modo Calidad?
- ¿Qué toolkit de UI en Rust se va a usar? De eso depende si son viables degradados, sombras, esquinas redondeadas y la carga de fuentes, y cuánto se puede acercar al objetivo de RAM.
- ¿Ventana sin marco con barra de título propia de 34 px (como Electron) o decoraciones nativas del sistema? ¿Mismo tamaño 1300×820 o una ventana más chica?
- ¿Se replica la disposición de Inicio (menú lateral de 262 px + héroe) o una vista compacta de una sola columna con héroe arriba y grilla de instancias abajo, sin menú lateral?
- ¿Dónde va y cómo se llama el botón para volver al modo Electron ("Modo Calidad")? Propongo un `.btn` normal en la barra superior o en el pie junto a la cuenta.
- ¿Qué idiomas debe traer el MVP: solo español, español + inglés, o el `language` de settings.json?
- ¿Se muestran íconos remotos de instancia y caras de jugador (requiere red y caché) o alcanza con la inicial y el logo?
- ¿El planeta del héroe y las estrellas quedan estáticos en Modo Rendimiento, o se quiere alguna animación aunque cueste CPU/GPU?
