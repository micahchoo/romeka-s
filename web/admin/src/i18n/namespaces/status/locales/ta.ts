/**
 * The Tamil system status messages.
 *
 * @machine-translated: written by a language model and not yet reviewed by a
 * reader of Tamil. Correct a string here; a later run of
 * `scripts/translate-locales.mjs` keeps it. It is typed `StatusMessages`, so a
 * key added to English and not here is a `tsc` error.
 */
import type { StatusMessages } from '../index';

export const ta: StatusMessages = {
  'status.title': 'எல்லாம் வேலை செய்கிறதா?',
  'status.backup': 'காப்புப்பிரதி',
  'status.backupGood': 'கடைசி காப்புப்பிரதி: {date}.',
  'status.backupFailed': '{date} அன்று எடுத்த காப்புப்பிரதி தோல்வியடைந்தது.',
  'status.backupOld': '{date} க்குப் பிறகு புதிய காப்புப்பிரதி இல்லை.',
  'status.backupUnknown': 'எந்தக் காப்புப்பிரதியும் அறியப்படவில்லை.',
  'status.backupNew': 'இதுவரை எந்தக் காப்புப்பிரதியும் அறியப்படவில்லை.',
  'status.backupNote': 'ஒவ்வொரு இரவும் காப்புப்பிரதி எடுக்குமாறு சேவையகத்தைக் கவனிப்பவரிடம் கேளுங்கள்.',
  'status.backupElsewhere': 'உங்கள் காப்புப்பிரதிகள் வேறு வழியில் எடுக்கப்படுகின்றன. அவை இங்கே சரிபார்க்கப்படுவதில்லை.',
  'status.elsewhere': 'எங்கள் காப்புப்பிரதிகள் வேறு வழியில் எடுக்கப்படுகின்றன',
  'status.here': 'காப்புப்பிரதிகளை இங்கே சரிபார்',
  'status.saveFailed': 'இது சேமிக்கப்படவில்லை: {message}',
  'status.files': 'கோப்புகள்',
  'status.filesNone': 'இதுவரை கோப்புகள் எதுவும் சேமிக்கப்படவில்லை.',
  'status.filesGood': 'சேமித்த {count} கோப்புகள் பார்க்கப்பட்டன: எல்லாம் உள்ளன.',
  'status.filesMissing': 'பார்க்கப்பட்ட {count} கோப்புகளில் {missing} காணவில்லை.',
  'status.filesMissingNote':
    'இப்போது கோப்புகளைச் சேர்க்க வேண்டாம்: அவற்றை வைத்திருக்கும் வட்டு அணைந்திருக்கலாம். சேவையகத்தைக் கவனிப்பவரிடம் கேளுங்கள்.',
  'status.filesSilent': 'கோப்புகளை வைத்திருக்கும் இடம் பதிலளிக்கவில்லை.',
  'status.jobs': 'பணிகள்',
  'status.jobsGood': 'கடந்த 7 நாட்களில் எந்தப் பணியும் தோல்வியடையவில்லை.',
  'status.jobsFailed': '{date} அன்று ஒரு பணி தோல்வியடைந்தது.',
  'status.jobsWaiting': 'ஒரு பணி {date} முதல் காத்திருக்கிறது, தொடங்கவில்லை.',
  'status.jobsOpen': 'பணியைத் திற',
};
