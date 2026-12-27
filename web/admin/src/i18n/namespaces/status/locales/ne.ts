/**
 * The Nepali system status messages.
 *
 * @machine-translated: written by a language model and not yet reviewed by a
 * reader of Nepali. Correct a string here; a later run of
 * `scripts/translate-locales.mjs` keeps it. It is typed `StatusMessages`, so a
 * key added to English and not here is a `tsc` error.
 */
import type { StatusMessages } from '../index';

export const ne: StatusMessages = {
  'status.title': 'के सबै कुरा ठीक चलिरहेको छ?',
  'status.backup': 'ब्याकअप',
  'status.backupGood': 'पछिल्लो ब्याकअप: {date}।',
  'status.backupFailed': '{date} को ब्याकअप असफल भयो।',
  'status.backupOld': '{date} पछि नयाँ ब्याकअप छैन।',
  'status.backupUnknown': 'कुनै ब्याकअपको जानकारी छैन।',
  'status.backupNew': 'अहिलेसम्म कुनै ब्याकअपको जानकारी छैन।',
  'status.backupNote': 'सर्भरको हेरचाह गर्ने व्यक्तिलाई हरेक रात ब्याकअप बनाउन भन्नुहोस्।',
  'status.backupElsewhere': 'तपाईंका ब्याकअपहरू अर्कै तरिकाले बनाइन्छन्। तिनको जाँच यहाँ हुँदैन।',
  'status.elsewhere': 'हाम्रा ब्याकअपहरू अर्कै तरिकाले बनाइन्छन्',
  'status.here': 'ब्याकअपको जाँच यहाँ गर्नुहोस्',
  'status.saveFailed': 'यो सुरक्षित गरिएन: {message}',
  'status.files': 'फाइलहरू',
  'status.filesNone': 'अहिलेसम्म कुनै फाइल राखिएको छैन।',
  'status.filesGood': 'राखिएका {count} फाइल हेरिए: सबै छन्।',
  'status.filesMissing': 'हेरिएका {count} फाइलमध्ये {missing} हराएका छन्।',
  'status.filesMissingNote':
    'अहिले फाइल नथप्नुहोस्: फाइल राख्ने डिस्क बन्द हुन सक्छ। सर्भरको हेरचाह गर्ने व्यक्तिलाई सोध्नुहोस्।',
  'status.filesSilent': 'फाइल राख्ने ठाउँले जवाफ दिँदैन।',
  'status.jobs': 'कार्यहरू',
  'status.jobsGood': 'पछिल्ला 7 दिनमा कुनै कार्य असफल भएन।',
  'status.jobsFailed': '{date} मा एउटा कार्य असफल भयो।',
  'status.jobsWaiting': 'एउटा कार्य {date} देखि पर्खिरहेको छ र सुरु हुँदैन।',
  'status.jobsOpen': 'कार्य खोल्नुहोस्',
};
