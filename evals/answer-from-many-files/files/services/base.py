"""Shared HTTP client for the service modules. A failed request is retried up to `retries` times."""


class Client:
    def __init__(self, session, base_path, timeout, retries):
        self.session = session
        self.base_path = base_path
        self.timeout = timeout
        self.retries = retries

    def request(self, method, path, params=None):
        last = None
        for _ in range(self.retries + 1):
            try:
                return self.session.request(method, path, params=params, timeout=self.timeout)
            except ConnectionError as e:
                last = e
        raise last
