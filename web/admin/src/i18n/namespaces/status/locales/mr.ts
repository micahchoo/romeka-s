/**
 * The Marathi system status messages.
 *
 * @machine-translated: written by a language model and not yet reviewed by a
 * reader of Marathi. Correct a string here; a later run of
 * `scripts/translate-locales.mjs` keeps it. It is typed `StatusMessages`, so a
 * key added to English and not here is a `tsc` error.
 */
import type { StatusMessages } from '../index';

export const mr: StatusMessages = {
  'status.title': 'सर्व काही ठीक चालू आहे का?',
  'status.backup': 'बॅकअप',
  'status.backupGood': 'शेवटचा बॅकअप: {date}.',
  'status.backupFailed': '{date} चा बॅकअप अयशस्वी झाला.',
  'status.backupOld': '{date} नंतर नवीन बॅकअप नाही.',
  'status.backupUnknown': 'कोणत्याही बॅकअपची माहिती नाही.',
  'status.backupNew': 'अजून कोणत्याही बॅकअपची माहिती नाही.',
  'status.backupNote': 'सर्व्हरची काळजी घेणाऱ्या व्यक्तीला दररोज रात्री बॅकअप घेण्यास सांगा.',
  'status.backupElsewhere': 'तुमचे बॅकअप दुसऱ्या पद्धतीने घेतले जातात. ते येथे तपासले जात नाहीत.',
  'status.elsewhere': 'आमचे बॅकअप दुसऱ्या पद्धतीने घेतले जातात',
  'status.here': 'बॅकअप येथे तपासा',
  'status.saveFailed': 'हे जतन झाले नाही: {message}',
  'status.files': 'फाईल्स',
  'status.filesNone': 'अजून कोणतीही फाईल साठवलेली नाही.',
  'status.filesGood': 'साठवलेल्या {count} फाईल्स पाहिल्या: सर्व आहेत.',
  'status.filesMissing': 'पाहिलेल्या {count} साठवलेल्या फाईल्सपैकी {missing} गहाळ आहेत.',
  'status.filesMissingNote':
    'आत्ता फाईल्स जोडू नका: फाईल्स असलेली डिस्क बंद असू शकते. सर्व्हरची काळजी घेणाऱ्या व्यक्तीला विचारा.',
  'status.filesSilent': 'फाईल्स ठेवण्याची जागा उत्तर देत नाही.',
  'status.jobs': 'कार्ये',
  'status.jobsGood': 'गेल्या 7 दिवसांत कोणतेही कार्य अयशस्वी झाले नाही.',
  'status.jobsFailed': '{date} रोजी एक कार्य अयशस्वी झाले.',
  'status.jobsWaiting': 'एक कार्य {date} पासून थांबले आहे आणि सुरू होत नाही.',
  'status.jobsOpen': 'कार्य उघडा',
};
