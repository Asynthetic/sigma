import {
  Field,
  FieldDescription,
  FieldGroup,
  FieldTitle,
} from "../../ui/field";

export function AboutSettings() {
  return (
    <FieldGroup>
      <Field>
        <FieldTitle>Visual Manager</FieldTitle>
        <FieldDescription>
          <a
            href="https://github.com/Asynthetic/visual-manager"
            target="_blank"
            rel="noopener noreferrer"
            className="font-medium text-primary underline underline-offset-4"
          >
            Source code
          </a>
        </FieldDescription>
      </Field>
    </FieldGroup>
  );
}
