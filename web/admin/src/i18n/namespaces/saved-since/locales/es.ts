/**
 * The Spanish messages about a record saved in the meantime, written by hand.
 *
 * It is typed `SavedSinceMessages`, so a key added to English and not here is a
 * `tsc` error.
 */
import type { SavedSinceMessages } from '../index';

export const es: SavedSinceMessages = {
  'savedSince.other': '{name} guardó esto el {time}, después de que usted lo abriera.',
  'savedSince.you': 'Usted guardó esto en otra ventana el {time}, después de abrirlo aquí.',
  'savedSince.unknown': 'Esto se cambió el {time}, después de que usted lo abriera.',
  'savedSince.kept': 'Sus cambios aún no se han guardado. Siguen en este formulario.',
  'savedSince.open': 'Ver la versión guardada en una pestaña nueva',
  'savedSince.over': 'Guardar la mía encima',
};
