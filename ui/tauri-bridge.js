(function () {
  const { core, event } = window.__TAURI__;
  const invoke = core.invoke;

  async function hydrateVol(res) {
    if (!res || res.error || !res.volId) return res;
    const buf = await invoke('obtener_volumen', { volId: res.volId });
    res.vol = new Uint8Array(buf);
    delete res.volId;
    return res;
  }

  window.api = {
    abrir: async (dir, sec, modo) => hydrateVol(await invoke('abrir', { dir: dir || null, sec: !!sec, modo: modo || null })),
    abrirVdc: async (p, sec) => hydrateVol(await invoke('abrir_vdc', { p: p || null, sec: !!sec })),
    guardar: (state, como, _vol, anonimo) => invoke('guardar', { caseState: state, como: !!como, anonimo: !!anonimo }),
    enviarNube: (state, _vol) => invoke('enviar_nube', { caseState: state }),
    exportarDicom: (nombre, _vol, anonimo) => invoke('exportar_dicom', { nombre: nombre || null, anonimo: !!anonimo }),
    informe: (html, nombre, sufijo) => invoke('informe', { html, nombre: nombre || null, sufijo: sufijo || null }),
    png: (dataUrl, nombre) => invoke('png', { dataUrl, nombre }),
    stl: (buf, nombre) => invoke('stl', new Uint8Array(buf), { headers: { 'x-stl-name': String(nombre || 'modelo') } }),
    recientes: () => invoke('recientes'),
    cfgLeer: () => invoke('cfg_leer'),
    cfgGuardar: (cfg) => invoke('cfg_guardar', { cfg }),
    imagen: () => invoke('imagen'),
    imagenes: () => invoke('imagenes'),
    inicial: () => invoke('inicial'),
    cargaFallo: () => invoke('carga_fallo'),
    sucio: (v) => { invoke('sucio', { v: !!v }).catch(() => {}); },
    buscarActualizacion: () => invoke('buscar_actualizacion'),
    instalarActualizacion: () => invoke('instalar_actualizacion'),
    abrirUrl: (url) => invoke('abrir_url', { url }),
    infoEquipo: () => invoke('info_equipo'),
    driveEstado: (carpeta) => invoke('drive_estado', { carpeta: carpeta || null }),
    driveConectar: (carpeta) => invoke('drive_conectar', { carpeta: carpeta || null }),
    driveListar: (carpeta) => invoke('drive_listar', { carpeta: carpeta || null }),
    driveAbrir: async ({ carpeta, relPath }) => hydrateVol(await invoke('drive_abrir', { carpeta: carpeta || null, relPath })),
    driveSubir: ({ tipo, carpeta, paciente, state, nombre }) => invoke('drive_subir', {
      tipo: tipo || 'oim',
      carpeta: carpeta || null,
      paciente: paciente || null,
      caseState: state || {},
      nombre: nombre || null,
    }),
    rutaDeArchivo: () => '',
    voltearVolumen: (eje) => invoke('voltear_volumen', { eje }),
    diagnostico: (modo) => invoke('generar_diagnostico', { modo: modo || null }),
    onMenu: (fn) => { event.listen('menu', (e) => fn(e.payload)); },
    onAbrirVdc: (fn) => { event.listen('abrir-vdc', (e) => fn(e.payload)); },
    onAbrirDicom: (fn) => { event.listen('abrir-dicom', (e) => fn(e.payload)); },
    onProgreso: (fn) => { event.listen('carga-progreso', (e) => fn(e.payload)); },
    onDrop: ({ enter, leave, drop }) => {
      event.listen('tauri://drag-enter', () => { if (enter) enter(); });
      event.listen('tauri://drag-leave', () => { if (leave) leave(); });
      event.listen('tauri://drag-drop', (e) => {
        const paths = (e && e.payload && e.payload.paths) || [];
        if (drop && paths.length) drop(paths);
      });
    },
  };
})();
