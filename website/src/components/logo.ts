/**
 * The Sparkles mark, drawn once for every place it appears: the header and
 * the docs layout (Logo.astro), the landing page and the social cards
 * (src/pages/og/_card.ts). A large four-point sparkle with a small one beside
 * it. Keep it a single-colour mark; each place fills it with its own colour.
 */
export const logo = {
  /** The drawing's box; callers size it by height and keep the ratio. */
  width: 124,
  height: 100,
  paths: [
    // The large sparkle, centred at (50, 52).
    "M50 4C53.6 33.2 63.8 44.4 96 52C63.8 59.6 53.6 70.8 50 100C46.4 70.8 36.2 59.6 4 52C36.2 44.4 46.4 33.2 50 4Z",
    // The small sparkle, centred at (106, 18).
    "M106 0C107.3 11.3 110.2 15.4 124 18C110.2 20.6 107.3 24.7 106 36C104.7 24.7 101.8 20.6 88 18C101.8 15.4 104.7 11.3 106 0Z",
  ],
};
