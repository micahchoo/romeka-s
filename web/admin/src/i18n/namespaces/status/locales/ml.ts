/**
 * The Malayalam system status messages.
 *
 * @machine-translated: written by a language model and not yet reviewed by a
 * reader of Malayalam. Correct a string here; a later run of
 * `scripts/translate-locales.mjs` keeps it. It is typed `StatusMessages`, so a
 * key added to English and not here is a `tsc` error.
 */
import type { StatusMessages } from '../index';

export const ml: StatusMessages = {
  'status.title': 'എല്ലാം പ്രവർത്തിക്കുന്നുണ്ടോ?',
  'status.backup': 'ബാക്കപ്പ്',
  'status.backupGood': 'അവസാനത്തെ ബാക്കപ്പ്: {date}.',
  'status.backupFailed': '{date}-ലെ ബാക്കപ്പ് പരാജയപ്പെട്ടു.',
  'status.backupOld': '{date}-ന് ശേഷം പുതിയ ബാക്കപ്പ് ഇല്ല.',
  'status.backupUnknown': 'ഒരു ബാക്കപ്പിനെക്കുറിച്ചും അറിവില്ല.',
  'status.backupNew': 'ഇതുവരെ ഒരു ബാക്കപ്പിനെക്കുറിച്ചും അറിവില്ല.',
  'status.backupNote': 'എല്ലാ രാത്രിയും ബാക്കപ്പ് എടുക്കാൻ സെർവർ നോക്കുന്ന ആളോട് പറയുക.',
  'status.backupElsewhere': 'നിങ്ങളുടെ ബാക്കപ്പുകൾ മറ്റൊരു രീതിയിലാണ് എടുക്കുന്നത്. അവ ഇവിടെ പരിശോധിക്കുന്നില്ല.',
  'status.elsewhere': 'ഞങ്ങളുടെ ബാക്കപ്പുകൾ മറ്റൊരു രീതിയിലാണ് എടുക്കുന്നത്',
  'status.here': 'ബാക്കപ്പുകൾ ഇവിടെ പരിശോധിക്കുക',
  'status.saveFailed': 'ഇത് സംരക്ഷിച്ചില്ല: {message}',
  'status.files': 'ഫയലുകൾ',
  'status.filesNone': 'ഇതുവരെ ഫയലുകളൊന്നും സൂക്ഷിച്ചിട്ടില്ല.',
  'status.filesGood': 'സൂക്ഷിച്ച {count} ഫയലുകൾ നോക്കി: എല്ലാം ഉണ്ട്.',
  'status.filesMissing': 'നോക്കിയ {count} ഫയലുകളിൽ {missing} എണ്ണം കാണാനില്ല.',
  'status.filesMissingNote':
    'ഇപ്പോൾ ഫയലുകൾ ചേർക്കരുത്: അവ സൂക്ഷിക്കുന്ന ഡിസ്ക് ഓഫായിരിക്കാം. സെർവർ നോക്കുന്ന ആളോട് ചോദിക്കുക.',
  'status.filesSilent': 'ഫയലുകൾ സൂക്ഷിക്കുന്ന ഇടം പ്രതികരിക്കുന്നില്ല.',
  'status.jobs': 'ജോലികൾ',
  'status.jobsGood': 'കഴിഞ്ഞ 7 ദിവസത്തിൽ ഒരു ജോലിയും പരാജയപ്പെട്ടില്ല.',
  'status.jobsFailed': '{date}-ന് ഒരു ജോലി പരാജയപ്പെട്ടു.',
  'status.jobsWaiting': 'ഒരു ജോലി {date} മുതൽ കാത്തിരിക്കുന്നു, തുടങ്ങുന്നില്ല.',
  'status.jobsOpen': 'ജോലി തുറക്കുക',
};
