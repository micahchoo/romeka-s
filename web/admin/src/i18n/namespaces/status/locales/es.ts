/**
 * The Spanish system status messages. No reader of Spanish has reviewed them yet.
 *
 * It is typed `StatusMessages`, so a key added to English and not here is a
 * `tsc` error.
 */
import type { StatusMessages } from '../index';

export const es: StatusMessages = {
  'status.title': '¿Funciona todo?',
  'status.backup': 'Copia de seguridad',
  'status.backupGood': 'Última copia de seguridad: {date}.',
  'status.backupFailed': 'La copia de seguridad del {date} falló.',
  'status.backupOld': 'No hay ninguna copia de seguridad nueva desde el {date}.',
  'status.backupUnknown': 'No se conoce ninguna copia de seguridad.',
  'status.backupNew': 'Aún no se conoce ninguna copia de seguridad.',
  'status.backupNote': 'Pida a la persona que cuida del servidor que haga una copia de seguridad cada noche.',
  'status.backupElsewhere': 'Sus copias de seguridad se hacen de otra manera. Aquí no se comprueban.',
  'status.elsewhere': 'Nuestras copias de seguridad se hacen de otra manera',
  'status.here': 'Comprobar aquí las copias de seguridad',
  'status.saveFailed': 'Esto no se guardó: {message}',
  'status.files': 'Archivos',
  'status.filesNone': 'Aún no hay archivos guardados.',
  'status.filesGood': '{count} archivos guardados revisados: están todos.',
  'status.filesMissing': 'Faltan {missing} de los {count} archivos guardados revisados.',
  'status.filesMissingNote':
    'No añada archivos ahora: puede que el disco que los guarda esté desconectado. Pregunte a la persona que cuida del servidor.',
  'status.filesSilent': 'El lugar donde se guardan los archivos no responde.',
  'status.jobs': 'Trabajos',
  'status.jobsGood': 'Ningún trabajo falló en los últimos 7 días.',
  'status.jobsFailed': 'Un trabajo falló el {date}.',
  'status.jobsWaiting': 'Un trabajo espera desde el {date} y no empieza.',
  'status.jobsOpen': 'Abrir el trabajo',
};
