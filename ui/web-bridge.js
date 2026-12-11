(function () {
  let curSessionId = null;
  // Casos abiertos en esta pestaña: se avisa al servidor cada 5 minutos que
  // siguen en uso, para que no los libere cuando haya muchos usuarios.
  const abiertos = new Set();
  setInterval(() => {
    for (const id of abiertos) {
      fetch('/api/keepalive/' + encodeURIComponent(id), { method: 'POST' })
        .then((r) => { if (r.status === 404) abiertos.delete(id); })
        .catch(() => {});
    }
  }, 5 * 60 * 1000);

  function pickFiles({ accept = '', multiple = false, directory = false } = {}) {
    return new Promise((resolve) => {
      const inp = document.createElement('input');
      inp.type = 'file';
      if (accept) inp.accept = accept;
      if (multiple) inp.multiple = true;
      if (directory) inp.webkitdirectory = true;
      inp.onchange = () => resolve(inp.files && inp.files.length ? Array.from(inp.files) : null);
      inp.oncancel = () => resolve(null);
      inp.click();
    });
  }

  function triggerDownload(blob, filename) {
    const u = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = u;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(u), 5000);
  }

  async function uploadFiles(files, sec) {
    if (!files || !files.length) return null;
    try {
      const fd = new FormData();
      for (const f of files) fd.append('file', f, f.name);
      const r = await fetch('/api/upload', { method: 'POST', body: fd });
      const j = await r.json().catch(() => ({}));
      if (r.status === 413 && !j.error) return { error: 'El archivo supera el tamaño máximo permitido por el servidor.' };
      if (!r.ok || j.error) return { error: j.error || 'No se pudo procesar el archivo.' };
      const vr = await fetch('/api/volume/' + encodeURIComponent(j.id));
      if (!vr.ok) return { error: 'No se pudo descargar el volumen procesado.' };
      const buf = await vr.arrayBuffer();
      if (!sec) curSessionId = j.id;
      abiertos.add(j.id);
      const out = { meta: j.meta, vol: new Uint8Array(buf) };
      if (j.state) out.state = j.state;
      return out;
    } catch (err) {
      return { error: 'Se perdió la conexión con el servidor al abrir el archivo.' };
    }
  }

  window.api = {
    abrir: async (_dir, sec, modo) => {
      const files = await pickFiles(
        modo === 'archivo'
          ? { accept: '.zip,.rar,.dcm,.ima', multiple: true }
          : { directory: true, multiple: true }
      );
      return uploadFiles(files, sec);
    },
    abrirVdc: async (_p, sec) => {
      const files = await pickFiles({ accept: '.o3d,.oim,.vdc' });
      return uploadFiles(files, sec);
    },
    guardar: async (state, _como, _vol, anonimo) => {
      if (!curSessionId) return { error: 'No hay ningún caso abierto' };
      const r = await fetch('/api/save/' + encodeURIComponent(curSessionId), {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ state, anonimo: !!anonimo }),
      });
      if (!r.ok) return { error: 'No se pudo generar el archivo .oim' };
      const blob = await r.blob();
      const name = (anonimo ? 'Caso anónimo' : (state && state.nombre) || 'caso') + '.o3d';
      triggerDownload(blob, name);
      return { path: name, mb: +(blob.size / 1048576).toFixed(1), rapido: false };
    },
    enviarNube: async (state, vol) => window.api.guardar(state, true, vol, false),
    exportarDicom: async (nombre, _vol, anonimo) => {
      if (!curSessionId) return { error: 'No hay ningún caso abierto' };
      const r = await fetch('/api/export-dicom/' + encodeURIComponent(curSessionId), {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ nombre: nombre || 'estudio', anonimo: !!anonimo }),
      });
      if (!r.ok) return { error: 'No se pudo exportar DICOM (.zip)' };
      const blob = await r.blob();
      const fname = (anonimo ? 'Caso anónimo' : nombre || 'estudio') + ' - DICOM.zip';
      triggerDownload(blob, fname);
      return { path: fname, mb: +(blob.size / 1048576).toFixed(1) };
    },
    informe: async (html) => {
      const w = window.open('', '_blank');
      if (!w) return { error: 'Permite ventanas emergentes para imprimir o guardar el informe PDF.' };
      w.document.open();
      w.document.write(html);
      w.document.close();
      setTimeout(() => w.print(), 350);
      return 'impresion-navegador';
    },
    png: async (dataUrl, nombre) => {
      const res = await fetch(dataUrl);
      triggerDownload(await res.blob(), (nombre || 'captura') + '.png');
      return (nombre || 'captura') + '.png';
    },
    stl: async (buf, nombre) => {
      triggerDownload(new Blob([buf], { type: 'application/octet-stream' }), (nombre || 'modelo') + '.stl');
      return (nombre || 'modelo') + '.stl';
    },
    recientes: async () => [],
    cfgLeer: async () => {
      try { return JSON.parse(localStorage.getItem('scan3d_clinica') || '{}'); } catch { return {}; }
    },
    cfgGuardar: async (cfg) => {
      try { localStorage.setItem('scan3d_clinica', JSON.stringify(cfg)); return true; } catch { return false; }
    },
    imagen: async () => {
      const files = await pickFiles({ accept: 'image/png,image/jpeg' });
      if (!files || !files.length) return null;
      return new Promise((res) => {
        const rd = new FileReader();
        rd.onload = () => res(rd.result);
        rd.readAsDataURL(files[0]);
      });
    },
    imagenes: async () => {
      const files = await pickFiles({ accept: 'image/png,image/jpeg,image/webp', multiple: true });
      if (!files || !files.length) return [];
      return Promise.all(
        files.map(
          (f) =>
            new Promise((res) => {
              const rd = new FileReader();
              rd.onload = () => res({ nombre: f.name.replace(/\.[^.]+$/, ''), dataUrl: rd.result });
              rd.readAsDataURL(f);
            })
        )
      );
    },
    inicial: async () => ({ dir: null, vdc: null }),
    cargaFallo: async () => true,
    sucio: () => {},
    buscarActualizacion: async () => ({ actual: 'web', nueva: false }),
    instalarActualizacion: async () => ({ error: 'La versión web se actualiza en el servidor.' }),
    reiniciar: async () => location.reload(),
    onActualizacionProgreso: () => {},
    abrirUrl: (u) => { if (/^https:\/\//.test(u)) window.open(u, '_blank', 'noopener'); },
    infoEquipo: async () => ({ cores: navigator.hardwareConcurrency || 4, ramGb: navigator.deviceMemory || 0 }),
    driveEstado: async () => ({ instalado: false, conectado: false }),
    driveConectar: async () => ({ error: 'En la versión web sube tus archivos directamente desde el navegador.' }),
    driveListar: async () => ({ items: [] }),
    driveAbrir: async () => ({ error: 'No disponible en modo web.' }),
    driveSubir: async () => ({ error: 'Usa Guardar (.oim) o Exportar DICOM (.zip) en modo web.' }),
    rutaDeArchivo: () => '',
    onMenu: () => {},
    onAbrirVdc: () => {},
    onProgreso: () => {},
  };
})();
