import { state } from "@askrjs/askr";
import { scheduleTimeout } from "@askrjs/askr/fx";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogOverlay,
  DialogPortal,
  DialogTitle,
} from "@askrjs/ui";
import { Block, Button, Field, FieldError, Form, Input, Label } from "@askrjs/themes/components";

import { createDatabaseMutation } from "@/features/query/query-actions";
import { apiErrorMessage } from "@/shared/errors/api";

interface CreateDatabaseDialogProps {
  onClose: () => void;
  onCreated: (name: string) => Promise<void>;
}

type CreateDatabaseResult = { database: string } | { error: string };
type Submission = "manual" | "reviewed";
type ReviewedSubmitEvent = SubmitEvent & {
  agentInvoked?: boolean;
  respondWith?: (result: Promise<CreateDatabaseResult>) => void;
};

const databaseFormTool = {
  toolname: "cassie_prepare_create_database",
  tooldescription: "Prefill a database name for the operator to review and submit.",
};

export function CreateDatabaseDialog({ onClose, onCreated }: CreateDatabaseDialogProps) {
  const createDatabase = createDatabaseMutation();
  const [name, setName] = state("");
  const [error, setError] = state<string | null>(null);
  const [submission, setSubmission] = state<Submission | null>(null);
  const pending = submission() !== null;

  async function create(databaseName: string): Promise<CreateDatabaseResult> {
    if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(databaseName)) {
      const error =
        "Use a letter or underscore first, followed by letters, numbers, or underscores.";
      setError(error);
      return { error };
    }
    setError(null);
    try {
      const database = await createDatabase.execute(databaseName);
      await onCreated(database.name);
      return { database: database.name };
    } catch (caught) {
      const error = apiErrorMessage(caught);
      setError(error);
      return { error };
    }
  }

  function handleSubmit(event: ReviewedSubmitEvent) {
    event.preventDefault();
    if (submission() !== null) return;
    const form = event.target instanceof HTMLFormElement ? event.target : null;
    const input = form ? new FormData(form).get("database") : name();
    const reviewed =
      form !== null && event.agentInvoked === true && typeof event.respondWith === "function";
    setSubmission(reviewed ? "reviewed" : "manual");
    const result = create(typeof input === "string" ? input.trim() : "");
    if (reviewed) event.respondWith?.(result);
    void result.then((response) => {
      const finish = () => {
        if (form && !form.isConnected) return;
        if ("database" in response) onClose();
        else setSubmission(null);
      };
      // Native WebMCP must receive the promise result before removing or changing its form.
      if (reviewed) scheduleTimeout(0, finish);
      else finish();
    });
  }

  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogPortal>
        <DialogOverlay />
        <DialogContent>
          <DialogTitle>Create database</DialogTitle>
          <DialogDescription>Create a database and open its first query tab.</DialogDescription>
          <Form {...databaseFormTool} class="cassie-query-dialog-form" onSubmit={handleSubmit}>
            <Field invalid={error() !== null}>
              <Label for="create-database-name">Database name</Label>
              <Input
                id="create-database-name"
                name="database"
                autocomplete="off"
                required
                // A disabled or read-only input changes the native tool's schema.
                disabled={submission() === "manual"}
                value={name()}
                onInput={(event) => setName((event.target as HTMLInputElement).value)}
              />
              {error() ? <FieldError>{error()}</FieldError> : null}
            </Field>
            <Block direction="row" gap="md" justify="end">
              <DialogClose asChild>
                <Button type="button" variant="ghost" disabled={pending} onPress={onClose}>
                  Cancel
                </Button>
              </DialogClose>
              <Button type="submit" variant="primary" disabled={pending}>
                {pending ? "Creating…" : "Create database"}
              </Button>
            </Block>
          </Form>
        </DialogContent>
      </DialogPortal>
    </Dialog>
  );
}
