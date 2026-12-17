"""The surveys service client."""

from services.base import Client

BASE_PATH = "/api/surveys"
TIMEOUT_SECS = 5
MAX_RETRIES = 5


class SurveysClient(Client):
    """Talks to the surveys service."""

    def __init__(self, session):
        super().__init__(session, BASE_PATH, timeout=TIMEOUT_SECS, retries=MAX_RETRIES)

    def get(self, item_id):
        return self.request("GET", f"{BASE_PATH}/{item_id}")

    def list(self, page=1):
        return self.request("GET", BASE_PATH, params={"page": page})
