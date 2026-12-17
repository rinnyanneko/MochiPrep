import { directionPalette, type DirectionColors } from './direction-colors';
import { sideLabel } from './effect';
import { currentLocale, type Locale } from './i18n';
import { directionTerm } from './terms';

/** The words and colours Discord and Telegram messages use, as `/api/settings/notifications/wording` takes them. */
export interface NotificationWording {
  locale: Locale;
  long: string;
  short: string;
  openLong: string;
  openShort: string;
  closeLong: string;
  closeShort: string;
  rise: string;
  fall: string;
}

/**
 * What the interface says right now. The backend sends messages with no page open, so it keeps
 * this copy instead of repeating the rules for terms and languages.
 */
export function notificationWording(colors: DirectionColors): NotificationWording {
  return {
    locale: currentLocale(),
    long: directionTerm('LONG'),
    short: directionTerm('SHORT'),
    openLong: sideLabel('BUY', 'OPEN'),
    openShort: sideLabel('SELL', 'OPEN'),
    closeLong: sideLabel('SELL', 'CLOSE'),
    closeShort: sideLabel('BUY', 'CLOSE'),
    // The dark shades, whatever the app's own theme: they stand out on both of Discord's.
    ...directionPalette(colors, 'dark'),
  };
}
