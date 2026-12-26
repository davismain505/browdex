// A reply points to a single section of an earlier turn. Never include siblings
// or later turns when walking back from that section.
export function contextFor(turns, target) {
  if (!target) {
    return turns.filter(t => !t.parent && t.sections && !t.guide)
      .map(({question, sections}) => ({question, sections, focused: false}));
  }
  const history = [];
  const index = new Map(turns.map(t => [t.id, t]));
  while (target) {
    const turn = index.get(target.turn);
    if (!turn?.sections?.[target.section]) throw new Error('Reply target unavailable');
    history.push({question: turn.question, sections: [turn.sections[target.section]], focused: true});
    index.delete(turn.id);
    target = turn.parent;
  }
  return history.reverse();
}
