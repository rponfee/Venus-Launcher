// Proyecto de Supabase de la app del celular: el mismo del launcher (src/main/core/cloud-defaults.js).
// La anon key es pública por diseño: lo que protege los datos son las políticas RLS. Jamás va acá una clave secreta.
(function (root) {
  'use strict';
  const url = 'https://zewvdxafemokzheooyca.supabase.co';
  const config = Object.freeze({
    url,
    anonKey: 'eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJzdXBhYmFzZSIsInJlZiI6Inpld3ZkeGFmZW1va3poZW9veWNhIiwicm9sZSI6ImFub24iLCJpYXQiOjE3OTgyOTgzMTUsImV4cCI6MjExMzg3NDMxNX0.vwYwqWi6OUpwxOGTF-5hOgzRYxsch5vXymy4wWBqh1E',
    storageKey: 'venus-auth', // la misma clave con la que supabase-js guarda la sesión en el launcher
    pushFunction: url + '/functions/v1/push-notify',
  });
  root.VenusApp = Object.assign(root.VenusApp || {}, { config });
  if (typeof module === 'object' && module.exports) module.exports = config;
})(globalThis);
