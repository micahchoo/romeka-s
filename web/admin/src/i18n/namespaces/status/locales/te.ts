/**
 * The Telugu system status messages.
 *
 * @machine-translated: written by a language model and not yet reviewed by a
 * reader of Telugu. Correct a string here; a later run of
 * `scripts/translate-locales.mjs` keeps it. It is typed `StatusMessages`, so a
 * key added to English and not here is a `tsc` error.
 */
import type { StatusMessages } from '../index';

export const te: StatusMessages = {
  'status.title': 'అన్నీ పనిచేస్తున్నాయా?',
  'status.backup': 'బ్యాకప్',
  'status.backupGood': 'చివరి బ్యాకప్: {date}.',
  'status.backupFailed': '{date} నాటి బ్యాకప్ విఫలమైంది.',
  'status.backupOld': '{date} తర్వాత కొత్త బ్యాకప్ లేదు.',
  'status.backupUnknown': 'ఏ బ్యాకప్ గురించీ సమాచారం లేదు.',
  'status.backupNew': 'ఇంకా ఏ బ్యాకప్ గురించీ సమాచారం లేదు.',
  'status.backupNote': 'ప్రతి రాత్రి బ్యాకప్ చేయమని సర్వర్‌ను చూసుకునే వ్యక్తిని అడగండి.',
  'status.backupElsewhere': 'మీ బ్యాకప్‌లు మరో విధంగా చేయబడతాయి. వాటిని ఇక్కడ తనిఖీ చేయరు.',
  'status.elsewhere': 'మా బ్యాకప్‌లు మరో విధంగా చేయబడతాయి',
  'status.here': 'బ్యాకప్‌లను ఇక్కడ తనిఖీ చేయి',
  'status.saveFailed': 'ఇది సేవ్ కాలేదు: {message}',
  'status.files': 'ఫైళ్లు',
  'status.filesNone': 'ఇంకా ఏ ఫైళ్లూ నిల్వ చేయలేదు.',
  'status.filesGood': 'నిల్వ చేసిన {count} ఫైళ్లను చూశాం: అన్నీ ఉన్నాయి.',
  'status.filesMissing': 'చూసిన {count} ఫైళ్లలో {missing} కనిపించడం లేదు.',
  'status.filesMissingNote':
    'ఇప్పుడు ఫైళ్లు జోడించవద్దు: వాటిని ఉంచే డిస్క్ ఆఫ్‌లో ఉండవచ్చు. సర్వర్‌ను చూసుకునే వ్యక్తిని అడగండి.',
  'status.filesSilent': 'ఫైళ్లను ఉంచే చోటు స్పందించడం లేదు.',
  'status.jobs': 'పనులు',
  'status.jobsGood': 'గత 7 రోజులలో ఏ పనీ విఫలం కాలేదు.',
  'status.jobsFailed': '{date} న ఒక పని విఫలమైంది.',
  'status.jobsWaiting': 'ఒక పని {date} నుండి వేచి ఉంది, మొదలవడం లేదు.',
  'status.jobsOpen': 'పనిని తెరవండి',
};
