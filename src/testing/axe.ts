import axe from 'axe-core';

/**
 * The accessibility problems axe-core finds in `root`, one line each: the rule, the element and
 * what is wrong. Colour contrast is left out, since jsdom neither lays out nor paints. Landmarks
 * are checked only for the whole window (`window: true`), since one panel rendered alone has none.
 */
export async function axeProblems(root: Element, { window = false } = {}): Promise<string[]> {
  const { violations } = await axe.run(root, {
    resultTypes: ['violations'],
    rules: { 'color-contrast': { enabled: false }, region: { enabled: window } },
  });
  return violations.flatMap((violation) =>
    violation.nodes.map((node) => `${violation.id}: ${node.target.join(' ')}: ${violation.help}`),
  );
}
