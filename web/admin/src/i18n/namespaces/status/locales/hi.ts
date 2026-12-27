/**
 * The Hindi system status messages.
 *
 * @machine-translated: written by a language model and not yet reviewed by a
 * reader of Hindi. Correct a string here; a later run of
 * `scripts/translate-locales.mjs` keeps it. It is typed `StatusMessages`, so a
 * key added to English and not here is a `tsc` error.
 */
import type { StatusMessages } from '../index';

export const hi: StatusMessages = {
  'status.title': 'क्या सब कुछ ठीक चल रहा है?',
  'status.backup': 'बैकअप',
  'status.backupGood': 'पिछला बैकअप: {date}।',
  'status.backupFailed': '{date} का बैकअप विफल रहा।',
  'status.backupOld': '{date} के बाद कोई नया बैकअप नहीं है।',
  'status.backupUnknown': 'किसी बैकअप की जानकारी नहीं है।',
  'status.backupNew': 'अभी तक किसी बैकअप की जानकारी नहीं है।',
  'status.backupNote': 'सर्वर की देखभाल करने वाले व्यक्ति से हर रात बैकअप बनाने को कहें।',
  'status.backupElsewhere': 'आपके बैकअप दूसरे तरीके से बनते हैं। उनकी जाँच यहाँ नहीं होती।',
  'status.elsewhere': 'हमारे बैकअप दूसरे तरीके से बनते हैं',
  'status.here': 'बैकअप की जाँच यहाँ करें',
  'status.saveFailed': 'यह सहेजा नहीं गया: {message}',
  'status.files': 'फ़ाइलें',
  'status.filesNone': 'अभी तक कोई फ़ाइल संग्रहीत नहीं है।',
  'status.filesGood': '{count} संग्रहीत फ़ाइलें देखी गईं: सभी मौजूद हैं।',
  'status.filesMissing': 'देखी गई {count} संग्रहीत फ़ाइलों में से {missing} गायब हैं।',
  'status.filesMissingNote':
    'अभी कोई फ़ाइल न जोड़ें: हो सकता है कि फ़ाइलों वाली डिस्क बंद हो। सर्वर की देखभाल करने वाले व्यक्ति से पूछें।',
  'status.filesSilent': 'फ़ाइलें रखने की जगह से कोई उत्तर नहीं मिल रहा है।',
  'status.jobs': 'कार्य',
  'status.jobsGood': 'पिछले 7 दिनों में कोई कार्य विफल नहीं हुआ।',
  'status.jobsFailed': '{date} को एक कार्य विफल हुआ।',
  'status.jobsWaiting': 'एक कार्य {date} से प्रतीक्षा कर रहा है और शुरू नहीं हो रहा है।',
  'status.jobsOpen': 'कार्य खोलें',
};
