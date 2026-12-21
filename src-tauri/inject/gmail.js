(() => {
  try {
    const NoopNotification = function () {
      return { close() {}, addEventListener() {}, removeEventListener() {} };
    };
    NoopNotification.permission = 'denied';
    NoopNotification.requestPermission = () => Promise.resolve('denied');
    Object.defineProperty(window, 'Notification', {
      value: NoopNotification,
      configurable: true,
      writable: true,
    });
  } catch (e) {}
})();
