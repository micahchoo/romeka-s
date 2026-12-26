/**
 * The Nepali bulk delete messages.
 *
 * @machine-translated: written by `scripts/translate-locales.mjs` with sarvam-30b and
 * md-translator's checks, and not yet reviewed by a reader of Nepali. Correct
 * a string here; a later run keeps it. It is typed `BulkDeleteMessages`, so a key
 * added to English and not here is a `tsc` error.
 */
import type { BulkDeleteMessages } from '../index';

export const ne: BulkDeleteMessages = {
  'bulkDelete.scope.refused':
    'तपाईँको भूमिकाले टिक गरिएका वस्तुहरू मात्र मेटाउन सक्छ। मेटाउनका लागि वस्तुहरूमा टिक लगाउनुहोस्।',
  'bulkDelete.ask.note':
    'पूर्वावलोकनले के जान्छ भन्ने देखाउँछ। जबसम्म तपाईँ पुष्टि गर्नुहुन्न, केही पनि फोहोरमा जाँदैन।',
  'bulkDelete.confirm.itemsOne': '1 वस्तु फोहोरमा जान्छ।',
  'bulkDelete.confirm.itemsMany': '{count} वस्तुहरू फोहोरमा जान्छन्।',
  'bulkDelete.confirm.none': 'यी मध्ये कुनै पनि वस्तु तपाईँले मेटाउन सक्ने वस्तु होइन।',
  'bulkDelete.confirm.mediaOne': '1 मिडिया फाइल पनि: {size}।',
  'bulkDelete.confirm.mediaMany': '{count} मिडिया फाइलहरू जम्मा {size} मा सबै जान्छन्।',
  'bulkDelete.confirm.deniedOne': '1 वस्तु जुन तपाईँ मेटाउन सक्नुहुन्न, त्यो यथावत रहन्छ।',
  'bulkDelete.confirm.deniedMany':
    '{count} वस्तुहरू जुन तपाईँ मेटाउन सक्नुहुन्न, ती यथावत रहन्छन्।',
  'bulkDelete.confirm.samples': 'जान्ने पहिलो वस्तुहरू',
  'bulkDelete.confirm.trash':
    'तिनीहरू {days} दिनसम्म फोहोरमा रहन्छन्। त्यसपछि, Undo ले तिनीहरूलाई तिनीहरूको मिडिया र फाइलहरू सहित फिर्ता ल्याउँछ।',
  'bulkDelete.confirm.type': 'पुष्टि गर्न, {count} वस्तुहरूको सङ्ख्या टाइप गर्नुहोस्',
  'bulkDelete.confirm.moveOne': '1 वस्तुलाई फोहोरमा सार्नुहोस्',
  'bulkDelete.confirm.moveMany': '{count} वस्तुहरूलाई फोहोरमा सार्नुहोस्',
  'bulkDelete.empty.open': 'फोहोर खाली गर्नुहोस्…',
  'bulkDelete.empty.askAll':
    'फोहोरमा रहेका सबै कुराहरू स्थायी रूपमा मेटिन्छन्: मिडिया र फाइलसहितका वस्तुहरू, फाइलसहितका मिडिया, र वस्तु समूहहरू। ती मेटाइने कुराहरूलाई अब पूर्ववत गर्न सकिँदैन।',
  'bulkDelete.empty.confirm': 'फोहोर खाली गर्नुहोस्',
  'bulkDelete.empty.cancel': 'रद्द गर्नुहोस्',
  'bulkDelete.empty.emptied': 'फोहोर खाली छ।',
  'bulkDelete.empty.itemsOne': '1 वस्तु स्थायी रूपमा मेटाइयो।',
  'bulkDelete.empty.itemsMany': '{count} वस्तुहरू स्थायी रूपमा मेटिए।',
  'bulkDelete.empty.mediaOne': '1 मिडिया स्थायी रूपमा मेटाइयो।',
  'bulkDelete.empty.mediaMany': '{count} मिडिया स्थायी रूपमा मेटिए।',
  'bulkDelete.empty.setsOne': '1 वस्तु समूह स्थायी रूपमा मेटाइयो।',
  'bulkDelete.empty.setsMany': '{count} वस्तु समूहहरू स्थायी रूपमा मेटिए।',
  'bulkDelete.empty.nothing': 'फोहोर पहिले नै खाली थियो।',
  'bulkDelete.empty.going':
    'फोहोर अझै खाली गरिँदै छ। यो आफैँ जारी रहन्छ, त्यसैले तपाईं यो पृष्ठ छोड्न सक्नुहुन्छ।',
  'bulkDelete.item.checking': 'यो वस्तुसँग के-के जान्छन् जाँच गर्दै…',
  'bulkDelete.item.cannotCheck':
    'यस वस्तुसँग के-के जान्छन् जाँच गर्न सकिएन, त्यसैले अहिले यसलाई फोहोरमा सार्न सकिँदैन।',
  'bulkDelete.item.checkAgain': 'फेरि जाँच गर्नुहोस्',
  'bulkDelete.item.denied': 'तपाईँले यो वस्तु मेटाउन सक्नुहुन्न।',
  'bulkDelete.item.ask': '{name} लाई फोहोरमा सार्ने?',
  'bulkDelete.item.linked': 'अन्य अभिलेखहरू यससँग जोडिएका छन्:',
  'bulkDelete.item.linksBack':
    'यदि तपाईँले यसलाई पुनर्स्थापित गर्नुभयो भने तिनीहरूका लिङ्कहरू पुनः आउँछन्।',
  'bulkDelete.item.notLinked': 'यससँग केही पनि जोडिएको छैन।',
  'bulkDelete.item.trash':
    'फोहोरले यसलाई {days} दिनका लागि राख्छ। त्यसपछि, Items स्क्रिनमा Undo गर्दा यसको मिडिया र फाइलहरू सहित यसलाई फिर्ता राखिन्छ।',
  'bulkDelete.item.move': 'फोहोरमा सार्नुहोस्',
  'bulkDelete.item.moving': 'फोहोरमा सार्दै…',
  'bulkDelete.item.failed': '{name} लाई फोहोरमा सार्न सकिएन। यो पहिलेकै अवस्थामा रहन्छ।',
  'bulkDelete.item.trashed': '{name} लाई मेटाइयो।',
  'bulkDelete.item.undo': 'पूर्ववत (Undo)',
  'bulkDelete.item.undoing': '{name} लाई फिर्ता राखिँदैछ…',
  'bulkDelete.item.back': '{name} फिर्ता आयो।',
  'bulkDelete.item.notBack': '{name} फोहोरमै रहन्छ।',
  'bulkDelete.media.checking': 'यस मिडियासँग के-के सम्बन्धित छन्…',
  'bulkDelete.media.cannotCheck':
    'यस मिडियासँग के-के सम्बन्धित छन् भनी जाँच गर्न सकिएन, त्यसैले अहिले यसलाई फोहोरमा सार्न सकिँदैन।',
  'bulkDelete.media.denied': 'तपाईँले यो मिडिया मेटाउन सक्नुहुन्न।',
  'bulkDelete.media.file': 'यसको फाइल यससँगै जान्छ: {size}।',
  'bulkDelete.media.trash':
    'फोहोरले यसलाई {days} दिनका लागि राख्छ। त्यसपछि, मिडिया स्क्रिनमा अनडु (Undo) गर्दा यसलाई यसको फाइलसहित यसको वस्तुमा फिर्ता ल्याउँछ।',
  'bulkDelete.set.checking': 'यस वस्तु समूहसँग के-के सम्बन्धित छन्…',
  'bulkDelete.set.cannotCheck':
    'यस वस्तु समूहसँग के-के सम्बन्धित छन् भनी जाँच गर्न सकिएन, त्यसैले अहिले यसलाई फोहोरमा सार्न सकिँदैन।',
  'bulkDelete.set.denied': 'तपाईँले यो वस्तु समूह मेटाउन सक्नुहुन्न।',
  'bulkDelete.set.trash':
    'फोहोरले यसलाई {days} दिनका लागि राख्छ। त्यसपछि, वस्तु समूह स्क्रिनमा अनडु (Undo) गर्दा यसलाई यसका वस्तुहरू र यसलाई देखाउने साइटहरूसँगै फिर्ता ल्याउँछ।',
};
