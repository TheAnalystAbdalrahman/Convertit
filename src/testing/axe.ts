import axe from 'axe-core';

/**
 * The accessibility problems axe-core finds in `root`, one line each: the rule, the element and
 * what is wrong. Colour contrast is left out, since jsdom neither lays out nor paints; so are
 * landmarks, which belong to the whole window rather than one panel.
 */
export async function axeProblems(root: Element): Promise<string[]> {
  const { violations } = await axe.run(root, {
    resultTypes: ['violations'],
    rules: { 'color-contrast': { enabled: false }, region: { enabled: false } },
  });
  return violations.flatMap((violation) =>
    violation.nodes.map((node) => `${violation.id}: ${node.target.join(' ')}: ${violation.help}`),
  );
}
