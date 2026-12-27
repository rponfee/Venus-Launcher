'use strict';
// Proceso principal de Venus Launcher.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { app, BrowserWindow, Menu, shell, session, safeStorage, globalShortcut, desktopCapturer, nativeImage, systemPreferences } = require('electron');
const paths = require('./core/paths');
const http = require('./core/http');
const settings = require('./core/settings');
const accounts = require('./core/accounts');
const instances = require('./core/instances');
const servers = require('./core/servers');
const game = require('./core/game');
const secure = require('./core/secure');
const i18n = require('./core/i18n');
const ipc = require('./ipc');
const modulesLoader = require('./modules-loader');
const { APP_ID, createWindowBranding, applyTaskbarBranding } = require('./modules/windowsIntegration/branding');
const platformInfo = require('./core/platform');

let mainWindow = null;
let hiddenForGame = false;
const quitHooks = [];

// Solo existe en Windows (en macOS app.setAppUserModelId no está definido y cortaría el arranque).
if (process.platform === 'win32') app.setAppUserModelId(APP_ID);

function windowBranding() {
  return createWindowBranding({ app, nativeImage });
}

// Capturas de desarrollo (scripts/devshot.js): perfil temporal propio para poder correr varias a la vez.
const DEVSHOT = Boolean(process.env.VENUS_DEVSHOT);
const SMOKE_TEST = process.env.VENUS_SMOKE_TEST === '1' && Boolean(process.env.VENUS_DATA_DIR);
if (DEVSHOT) app.setPath('userData', path.join(os.tmpdir(), `venus-devshot-${process.pid}`));

function resolveDataDir() {
  if (process.env.VENUS_DATA_DIR) return process.env.VENUS_DATA_DIR;
  // Version portable (electron-builder "portable"): los datos viajan junto al .exe
  if (process.env.PORTABLE_EXECUTABLE_DIR) return path.join(process.env.PORTABLE_EXECUTABLE_DIR, 'VenusData');
  try {
    const cfg = JSON.parse(fs.readFileSync(path.join(app.getPath('userData'), 'venus-location.json'), 'utf8'));
    if (cfg.dataDir) return cfg.dataDir;
  } catch {
    /* ubicacion por defecto */
  }
  return path.join(app.getPath('appData'), '.venuslauncher');
}

function openLoginWindow(url, redirectPrefix) {
  return new Promise((resolve, reject) => {
    const w = new BrowserWindow({
      width: 520,
      height: 720,
      parent: mainWindow || undefined,
      // En macOS una modal con padre es una hoja sin botón de cerrar: ahí va como ventana hija común.
      modal: platformInfo.loginWindowModal(Boolean(mainWindow)),
      title: i18n.t('core.loginWindowTitle'),
      autoHideMenuBar: true,
      backgroundColor: '#ffffff',
      icon: windowBranding().icon,
      webPreferences: { partition: `msa-${Date.now()}`, contextIsolation: true, nodeIntegration: false, sandbox: true },
    });
    // La particion propia del login no hereda los permisos de la ventana principal: se niegan todos.
    w.webContents.session.setPermissionRequestHandler((wc, permission, cb) => cb(false));
    w.webContents.session.setPermissionCheckHandler(() => false);
    let done = false;
    const check = (a, b) => {
      const u = typeof a?.url === 'string' ? a.url : typeof b === 'string' ? b : '';
      if (!done && u.startsWith(redirectPrefix)) {
        done = true;
        resolve(u);
        setImmediate(() => !w.isDestroyed() && w.close());
      }
    };
    w.webContents.on('will-redirect', check);
    w.webContents.on('will-navigate', check);
    w.webContents.on('did-navigate', check);
    w.webContents.on('did-redirect-navigation', check);
    w.webContents.setWindowOpenHandler(() => ({ action: 'deny' }));
    // macOS: Cmd+W la cierra (cuenta como cancelar). En Windows no se registra nada.
    if (process.platform === 'darwin') {
      w.webContents.on('before-input-event', (e, input) => {
        if (!platformInfo.isCloseWindowShortcut(input)) return;
        e.preventDefault();
        if (!w.isDestroyed()) w.close();
      });
    }
    w.on('closed', () => {
      if (done) return;
      // Codigo estable: la interfaz detecta la cancelacion por err.code, no por el texto traducido.
      const err = new Error(i18n.t('accounts.cancelled'));
      err.code = 'cancelled';
      reject(err);
    });
    w.loadURL(url);
  });
}

// Recarga en vivo para desarrollo (ver createWindow): espera a que terminen de guardarse los archivos.
function watchRenderer(win) {
  let timer = null;
  try {
    const watcher = fs.watch(path.join(__dirname, '../renderer'), { recursive: true }, (_evt, file) => {
      if (!file || /(^|[\\/])test[\\/]/.test(file)) return;
      clearTimeout(timer);
      timer = setTimeout(() => {
        if (!win.isDestroyed()) win.webContents.reloadIgnoringCache();
      }, 400);
    });
    win.once('closed', () => {
      clearTimeout(timer);
      watcher.close();
    });
  } catch (err) {
    console.warn('[live] no se pudo vigilar la interfaz:', err?.message || err);
  }
}

function createWindow() {
  const branding = windowBranding();
  mainWindow = new BrowserWindow({
    width: 1300,
    height: 820,
    minWidth: 1040,
    minHeight: 680,
    frame: false,
    show: false,
    title: 'Venus Launcher',
    backgroundColor: '#100906',
    icon: branding.icon,
    webPreferences: {
      preload: path.join(__dirname, 'preload.js'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      spellcheck: false,
      backgroundThrottling: false,
    },
  });
  applyTaskbarBranding(mainWindow, branding);
  mainWindow.loadFile(path.join(__dirname, '../renderer/index.html'));
  // En capturas de desarrollo la ventana no roba el foco (el usuario puede estar usando la PC)
  // y los clics reales la atraviesan, para que no cambien de pagina durante las capturas.
  mainWindow.once('ready-to-show', () => (DEVSHOT || SMOKE_TEST ? mainWindow.showInactive() : mainWindow.show()));
  if (DEVSHOT && !process.env.VENUS_DEVSHOT_KEEP) mainWindow.setIgnoreMouseEvents(true);
  mainWindow.on('maximize', () => mainWindow.webContents.send('window:maximized', true));
  mainWindow.on('unmaximize', () => mainWindow.webContents.send('window:maximized', false));
  // Desarrollo: con VENUS_LIVE=1 (nunca en la app empaquetada) la interfaz se recarga sola al cambiar un archivo
  // de src/renderer. La variable se hereda al pasar por el modo Performance y volver.
  if (!app.isPackaged && process.env.VENUS_LIVE === '1') watchRenderer(mainWindow);

  // Links externos al navegador del sistema; nunca navegar fuera de la app.
  mainWindow.webContents.setWindowOpenHandler(({ url }) => {
    if (/^https?:\/\//i.test(url)) shell.openExternal(url);
    return { action: 'deny' };
  });
  mainWindow.webContents.on('will-navigate', (e, url) => {
    if (!url.startsWith('file://')) {
      e.preventDefault();
      if (/^https?:\/\//i.test(url)) shell.openExternal(url);
    }
  });
  mainWindow.on('closed', () => {
    mainWindow = null;
  });

  if (process.env.VENUS_DEVSHOT) {
    try {
      require(path.join(__dirname, '../../scripts/devshot.js'))(mainWindow, process.env.VENUS_DEVSHOT);
    } catch (err) {
      console.error('devshot', err);
    }
  }
}

// Atajo global para silenciar el Voice Chat. Solo se desregistra el atajo propio anterior (no los de
// otros modulos). Devuelve true si quedo registrado (o si se quito), false si es invalido o lo usa otra app.
let muteAccel = null;
function registerShortcut(accel) {
  if (muteAccel) {
    try {
      globalShortcut.unregister(muteAccel);
    } catch {
      /* ya no estaba registrado */
    }
    muteAccel = null;
  }
  const value = typeof accel === 'string' ? accel.trim() : '';
  if (!value) return true;
  try {
    const ok = globalShortcut.register(value, () => {
      if (mainWindow && !mainWindow.isDestroyed()) mainWindow.webContents.send('voice:toggle-mute');
    });
    if (ok) muteAccel = value;
    return Boolean(ok);
  } catch {
    return false; // atajo invalido
  }
}

// Que no cuenten las partidas de prueba (quiet) al decidir si quedan juegos abiertos.
function realGamesRunning() {
  return Object.values(game.status()).some((g) => !g?.quiet);
}

const cipher = require('./core/cipher').createCipher(safeStorage);

// Cambio de modo (native/docs/protocolo-modos.md): con --venus-auth corre el ayudante de cuentas sin ventana; si el
// modo Performance está abierto o hay que pasarle el control, modules/launchmode/boot.js se encarga y sale. En esos
// casos no se cargan los módulos, no se pide el candado de instancia única y no se crea ninguna ventana.
const bootMode = require('./modules/launchmode/boot').start({ app, safeStorage, resolveDataDir, devshot: DEVSHOT, smoke: SMOKE_TEST });

if (bootMode === 'normal') modulesLoader.preReady({ app });

if (bootMode !== 'normal') {
  // Nada más: el ayudante o el traspaso terminan el proceso por su cuenta.
} else if (!DEVSHOT && !app.requestSingleInstanceLock()) {
  app.quit();
} else {
  app.on('second-instance', (event, argv) => {
    if (mainWindow) {
      if (mainWindow.isMinimized()) mainWindow.restore();
      mainWindow.show();
      mainWindow.focus();
    }
    // Un acceso directo abrió otra copia con argumentos (--play-instance=<id>): los módulos los reciben acá.
    app.emit('venus:argv', Array.isArray(argv) ? argv : []);
  });

  app.whenReady().then(async () => {
    paths.setRoot(resolveDataDir());
    http.setUserAgent(`VenusLauncher/${app.getVersion()} (venus-launcher; Electron ${process.versions.electron})`);

    accounts.configure({ ...cipher, openLoginWindow });
    secure.configure(cipher);
    instances.setTrash((p) => shell.trashItem(p));
    servers.setTrash((p) => shell.trashItem(p));

    // Solo la página del launcher recibe permisos, nunca un marco incrustado.
    const { isAppPage, isPermissionRequester } = require('./core/permissions');
    const rendererFile = path.join(__dirname, '..', 'renderer', 'index.html');
    // Microfono para el Voice Chat; el resto de permisos se deniega. En macOS el sistema pregunta una vez por el
    // micrófono (NSMicrophoneUsageDescription en build.mac.extendInfo de package.json).
    const allowed = new Set(['media', 'clipboard-sanitized-write', 'notifications', 'fullscreen', 'display-capture']);
    session.defaultSession.setPermissionRequestHandler((wc, permission, cb, details) => {
      const ok = allowed.has(permission) && isPermissionRequester(wc, details, rendererFile);
      if (!ok || permission !== 'media' || process.platform !== 'darwin') return cb(ok);
      platformInfo.requestMediaAccess(details?.mediaTypes, systemPreferences).then(cb, () => cb(false));
    });
    session.defaultSession.setPermissionCheckHandler((wc, permission, _origin, details) => allowed.has(permission) && isPermissionRequester(wc, details, rendererFile));
    // Compartir pantalla en el Voice Chat: la pantalla principal (Electron no muestra selector propio salvo
    // el del sistema en macOS) y, en Windows, el sonido del equipo si la pagina pide audio (loopback).
    session.defaultSession.setDisplayMediaRequestHandler(
      (request, callback) => {
        if (!isAppPage(request.frame?.url, rendererFile) || request.frame !== mainWindow?.webContents.mainFrame) return callback({});
        let answered = false;
        const reply = (streams) => {
          if (answered) return;
          answered = true;
          try {
            callback(streams);
          } catch (err) {
            console.warn('[main] compartir pantalla:', err?.message || err);
          }
        };
        desktopCapturer
          .getSources({ types: ['screen', 'window'], thumbnailSize: { width: 0, height: 0 } })
          .then((sources) => {
            let primaryId = '';
            try {
              primaryId = String(require('electron').screen.getPrimaryDisplay().id);
            } catch {
              /* sin datos de pantallas */
            }
            const screens = sources.filter((s) => String(s.id).startsWith('screen:'));
            const video = screens.find((s) => primaryId && String(s.display_id) === primaryId) || screens[0] || sources[0];
            if (!video) return reply(null);
            const streams = { video };
            if (process.platform === 'win32' && request?.audioRequested) streams.audio = 'loopback';
            reply(streams);
          })
          .catch(() => reply(null));
      },
      { useSystemPicker: true },
    );

    const s = await settings.get();
    i18n.setLanguage(s.language || 'es');
    // macOS: menú de la aplicación (Cmd+C/V/X/A/Z en los campos de texto y Cmd+Q), en el idioma elegido.
    const appMenu = require('./core/app-menu');
    const installMenu = () => appMenu.install({ Menu, getWindow: () => mainWindow, t: i18n.t, appName: 'Venus Launcher' });
    installMenu();
    if (process.platform === 'darwin') {
      settings.onChange((_settings, patch) => {
        if (typeof patch?.language !== 'string') return;
        i18n.setLanguage(patch.language); // ipc.js también lo hace, pero después de avisar el cambio
        installMenu();
      });
    }
    const { send, handle, safePath } = ipc.register({ getWindow: () => mainWindow });
    await ipc.registerModules({
      app,
      handle,
      send,
      safePath,
      getWindow: () => mainWindow,
      onQuit: (fn) => quitHooks.push(fn),
    });
    registerShortcut(s.voice?.muteShortcut);
    // Devuelve si el atajo quedo registrado (false: invalido o en uso por otra aplicacion).
    handle('voice:setShortcut', (accel) => registerShortcut(accel));

    // Al iniciar/cerrar el juego: minimizar u ocultar segun los ajustes.
    game.events.on('state', async (id, st) => {
      // Partidas de prueba (por ejemplo, la busqueda del culpable de un crash): no se toca la ventana.
      if (!st || st.quiet) return;
      const cfg = await settings.get();
      if (!mainWindow || mainWindow.isDestroyed()) return;
      if (st.state === 'running') {
        // 'performance': el juego se lanzó acá porque no se pudo pasar al modo Performance (modules/launchmode.js).
        if (cfg.afterLaunch === 'minimize' || cfg.afterLaunch === 'performance') mainWindow.minimize();
        else if (cfg.afterLaunch === 'hide') {
          hiddenForGame = true;
          mainWindow.hide();
        }
      } else if ((st.state === 'stopped' || st.state === 'crashed') && !realGamesRunning()) {
        if (hiddenForGame || st.state === 'crashed') {
          hiddenForGame = false;
          mainWindow.show();
          mainWindow.focus();
        }
      }
    });

    createWindow();

    // macOS: clic en el ícono del Dock. Vuelve a mostrar la ventana (también si se ocultó al abrir el juego).
    app.on('activate', () => {
      if (!mainWindow || mainWindow.isDestroyed()) {
        createWindow();
        return;
      }
      hiddenForGame = false;
      if (mainWindow.isMinimized()) mainWindow.restore();
      mainWindow.show();
      mainWindow.focus();
    });
  });

  // Al salir: limpieza de los modulos (tuneles, UPnP, Discord...) y despues detener los servidores
  // con "stop" (guardan el mundo) antes de cerrar.
  let quitting = false;
  app.on('before-quit', (e) => {
    if (quitting) return;
    e.preventDefault();
    quitting = true;
    (async () => {
      const hooks = quitHooks.map((fn) => Promise.resolve().then(fn).catch((err) => console.error('[quit]', err)));
      await Promise.race([Promise.allSettled(hooks), new Promise((r) => setTimeout(r, 4000))]);
      if (servers.hasRunning()) {
        servers.stopAll();
        const started = Date.now();
        while (servers.hasRunning() && Date.now() - started < 40000) await new Promise((r) => setTimeout(r, 500));
        servers.killAll();
      }
      app.quit();
    })();
  });

  app.on('will-quit', () => {
    globalShortcut.unregisterAll();
  });

  // Igual en todas las plataformas: cerrar la ventana del launcher lo cierra (en macOS no queda abierto sin ventana).
  app.on('window-all-closed', () => {
    app.quit();
  });
}
