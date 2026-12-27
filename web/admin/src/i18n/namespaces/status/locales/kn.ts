/**
 * The Kannada system status messages.
 *
 * @machine-translated: written by a language model and not yet reviewed by a
 * reader of Kannada. Correct a string here; a later run of
 * `scripts/translate-locales.mjs` keeps it. It is typed `StatusMessages`, so a
 * key added to English and not here is a `tsc` error.
 */
import type { StatusMessages } from '../index';

export const kn: StatusMessages = {
  'status.title': 'ಎಲ್ಲವೂ ಕೆಲಸ ಮಾಡುತ್ತಿದೆಯೇ?',
  'status.backup': 'ಬ್ಯಾಕಪ್',
  'status.backupGood': 'ಕೊನೆಯ ಬ್ಯಾಕಪ್: {date}.',
  'status.backupFailed': '{date} ರ ಬ್ಯಾಕಪ್ ವಿಫಲವಾಗಿದೆ.',
  'status.backupOld': '{date} ರ ನಂತರ ಹೊಸ ಬ್ಯಾಕಪ್ ಇಲ್ಲ.',
  'status.backupUnknown': 'ಯಾವುದೇ ಬ್ಯಾಕಪ್ ಬಗ್ಗೆ ಮಾಹಿತಿ ಇಲ್ಲ.',
  'status.backupNew': 'ಇನ್ನೂ ಯಾವುದೇ ಬ್ಯಾಕಪ್ ಬಗ್ಗೆ ಮಾಹಿತಿ ಇಲ್ಲ.',
  'status.backupNote': 'ಪ್ರತಿ ರಾತ್ರಿ ಬ್ಯಾಕಪ್ ಮಾಡುವಂತೆ ಸರ್ವರ್ ನೋಡಿಕೊಳ್ಳುವ ವ್ಯಕ್ತಿಯನ್ನು ಕೇಳಿ.',
  'status.backupElsewhere': 'ನಿಮ್ಮ ಬ್ಯಾಕಪ್‌ಗಳನ್ನು ಬೇರೆ ರೀತಿಯಲ್ಲಿ ಮಾಡಲಾಗುತ್ತದೆ. ಅವುಗಳನ್ನು ಇಲ್ಲಿ ಪರಿಶೀಲಿಸುವುದಿಲ್ಲ.',
  'status.elsewhere': 'ನಮ್ಮ ಬ್ಯಾಕಪ್‌ಗಳನ್ನು ಬೇರೆ ರೀತಿಯಲ್ಲಿ ಮಾಡಲಾಗುತ್ತದೆ',
  'status.here': 'ಬ್ಯಾಕಪ್‌ಗಳನ್ನು ಇಲ್ಲಿ ಪರಿಶೀಲಿಸಿ',
  'status.saveFailed': 'ಇದನ್ನು ಉಳಿಸಲಾಗಿಲ್ಲ: {message}',
  'status.files': 'ಫೈಲ್‌ಗಳು',
  'status.filesNone': 'ಇನ್ನೂ ಯಾವುದೇ ಫೈಲ್‌ಗಳನ್ನು ಸಂಗ್ರಹಿಸಿಲ್ಲ.',
  'status.filesGood': 'ಸಂಗ್ರಹಿಸಿದ {count} ಫೈಲ್‌ಗಳನ್ನು ನೋಡಲಾಗಿದೆ: ಎಲ್ಲವೂ ಇವೆ.',
  'status.filesMissing': 'ನೋಡಿದ {count} ಫೈಲ್‌ಗಳಲ್ಲಿ {missing} ಕಾಣೆಯಾಗಿವೆ.',
  'status.filesMissingNote':
    'ಈಗ ಫೈಲ್‌ಗಳನ್ನು ಸೇರಿಸಬೇಡಿ: ಅವುಗಳಿರುವ ಡಿಸ್ಕ್ ಆಫ್ ಆಗಿರಬಹುದು. ಸರ್ವರ್ ನೋಡಿಕೊಳ್ಳುವ ವ್ಯಕ್ತಿಯನ್ನು ಕೇಳಿ.',
  'status.filesSilent': 'ಫೈಲ್‌ಗಳಿರುವ ಸ್ಥಳ ಪ್ರತಿಕ್ರಿಯಿಸುತ್ತಿಲ್ಲ.',
  'status.jobs': 'ಕೆಲಸಗಳು',
  'status.jobsGood': 'ಕಳೆದ 7 ದಿನಗಳಲ್ಲಿ ಯಾವ ಕೆಲಸವೂ ವಿಫಲವಾಗಿಲ್ಲ.',
  'status.jobsFailed': '{date} ರಂದು ಒಂದು ಕೆಲಸ ವಿಫಲವಾಗಿದೆ.',
  'status.jobsWaiting': 'ಒಂದು ಕೆಲಸ {date} ರಿಂದ ಕಾಯುತ್ತಿದೆ, ಪ್ರಾರಂಭವಾಗುತ್ತಿಲ್ಲ.',
  'status.jobsOpen': 'ಕೆಲಸವನ್ನು ತೆರೆಯಿರಿ',
};
