/**
 * Запуск задачи по ключу с дедупликацией параллельных вызовов.
 *
 * Пока задача для ключа выполняется, повторные вызовы с тем же ключом не
 * создают новую, а ждут результат первой. Возвращаемый объект говорит,
 * кто есть кто: `initiated: true` — этот вызов запустил задачу (побочные
 * действия выполняет он), `initiated: false` — результат занят у первого.
 *
 * Нужно там, где один сбой рождает лавину событий: без дедупликации каждое
 * событие перезапускало бы полный цикл обработки (например, восстановление
 * трека и перезагрузку деки). Ключ освобождается сразу после завершения
 * задачи — успешного или нет, — так что следующий вызов стартует заново.
 */
export function singleFlight<K, V>(
  map: Map<K, Promise<V>>,
  key: K,
  task: () => Promise<V>,
): Promise<{ result: V; initiated: boolean }> {
  const running = map.get(key);
  if (running) {
    return running.then((result) => ({ result, initiated: false }));
  }
  const own = task();
  map.set(key, own);
  const clear = () => {
    if (map.get(key) === own) {
      map.delete(key);
    }
  };
  own.then(clear, clear);
  return own.then((result) => ({ result, initiated: true }));
}